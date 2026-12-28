//! An outward send is separate from recording an order sent by other means.
//! Review binds the supplier, the order, the rendered mail and any prior attempt.
use crate::{agent_operations::orders::revision, Order, Refusal, MANAGE_ORDERS, MODULE};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_mail::{Address, Mailer, Message};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Queue, Worker, HANDLERS, WORKERS,
};
use bilibi_templates::{
    Audience, DefaultText, Output, Slot, Template, Templates, Value as Fact, Variable,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, OnceLock};
use tokio_postgres::{GenericClient, Transaction};

const WORKER: &str = "supply_chain/purchase-order-email";
pub(crate) const HANDLER: &str = "supply_chain/purchasing.email";
const TEMPLATE: &str = "supply_chain.purchasing.order_email";
const SOURCE: Provenance = Provenance {
    module: MODULE,
    source: file!(),
    line: line!(),
};

inventory::submit! { Contribution::new(WORKERS, WORKER, SOURCE, &Worker {max_attempts: 3, validate: arguments}) }
inventory::submit! { Contribution::new(HANDLERS, WORKER, SOURCE, &HandlerBinding {service:HANDLER, capability: MANAGE_ORDERS}) }
inventory::submit! { Contribution::new(bilibi_templates::PLATFORM_CATALOGUE, TEMPLATE, SOURCE, &Template {
    key:TEMPLATE, label:"Purchase order email", audience:Audience::Anyone, outputs:&[Output::PlainText],
    slots:&[Slot::subject(),Slot::text("intro","Opening line")],
    variables:&[
        Variable::text("buyer","Buyer","Buyer", &["subject","intro"]),
        Variable::text("number","Order number","123", &["subject","intro"]),
        Variable::text("supplier","Supplier","Supplier", &["intro"]),
    ],
    base_language:"en",defaults:&[DefaultText{language:"en",version:"1",slots:&[
        ("subject","Purchase order #{{number}} from {{buyer}}"),
        ("intro","{{buyer}} has placed purchase order #{{number}} with {{supplier}}."),
    ]}],
}) }

fn arguments(value: Value) -> Result<Value> {
    if value.as_object().is_some_and(|o| o.len() == 2)
        && ["company", "order"]
            .iter()
            .all(|k| value[*k].as_i64().is_some_and(|i| i > 0))
    {
        Ok(value)
    } else {
        Err(Error::Invalid)
    }
}

pub(crate) struct Delivery {
    pub queue: Arc<Queue>,
    pub mailer: Arc<Mailer>,
    pub templates: Arc<Templates>,
    pub events: Arc<bilibi_events::Events>,
    pub authentication: Arc<bilibi_tenancy::Authentication>,
}
pub(crate) static DELIVERY: OnceLock<Arc<Delivery>> = OnceLock::new();

pub(crate) struct Review {
    pub message: Message,
    pub reply_to_name: Option<String>,
    pub total: String,
    pub expected: String,
    /// An earlier email may have reached the supplier.
    pub tried: bool,
    fingerprint: String,
}

pub(crate) const TRIED: &str =
    "An email was already tried, so check with the supplier before sending again.";
pub(crate) const PENDING: &str = "Being sent";

pub(crate) fn recipient(order: &Order) -> std::result::Result<Address, Refusal> {
    let supplier = order.supplier.as_ref().ok_or(Refusal::SupplierNotFound)?;
    if !supplier.active {
        return Err(Refusal::SupplierInactive);
    }
    Address::new(None, supplier.email.as_deref().unwrap_or_default())
        .map_err(|_| Refusal::SupplierEmail)
}

struct ReplyTo {
    address: Address,
    name: Option<String>,
}

fn build_reply_to(name: &str, email: &str) -> Option<ReplyTo> {
    let email = email.trim();
    if sign_in_only(email) {
        return None;
    }
    let name = name.trim();
    if let Some(Ok(address)) = (!name.is_empty()).then(|| Address::new(Some(name), email)) {
        return Some(ReplyTo {
            address,
            name: Some(name.to_owned()),
        });
    }
    Address::new(None, email).ok().map(|address| ReplyTo {
        address,
        name: None,
    })
}

/// Core keeps a company account's internal sign-in under the reserved
/// `.invalid` domain, which nothing can answer.
fn sign_in_only(email: &str) -> bool {
    email
        .rsplit('.')
        .next()
        .is_some_and(|tld| tld.eq_ignore_ascii_case("invalid"))
}

/// What the lines add up to, and the difference from the approved total. An
/// order approved before lines were rounded keeps the total people saw then
/// (`money.rs`), so its lines can add up to a little more or less. `None`
/// when a figure is too large to work out exactly.
struct Figures {
    subtotal: Decimal,
    tax: Decimal,
    rounding: Decimal,
}
fn figures(o: &Order) -> Option<Figures> {
    let (mut subtotal, mut tax) = (Decimal::ZERO, Decimal::ZERO);
    for line in &o.lines {
        // `money.rs` saturates; an amount that did must never leave Bilibi.
        line.quantity.checked_mul(line.unit_price)?;
        line.line_total
            .checked_mul(line.tax_rate.unwrap_or_default())?;
        subtotal = subtotal.checked_add(line.line_total)?;
        tax = tax.checked_add(line.tax_amount)?;
    }
    let rounding = o.total.checked_sub(subtotal.checked_add(tax)?)?;
    Some(Figures {
        subtotal,
        tax,
        rounding,
    })
}

fn details(o: &Order) -> std::result::Result<String, Refusal> {
    use std::fmt::Write;
    let sums = figures(o).ok_or(Refusal::EmailTotals)?;
    let money = |amount| bilibi_locale::money(amount, o.minor_units);
    let mut text = format!("Purchase order #{} · {}\n", o.order_number, o.currency_code);
    if o.amendment_count > 0 {
        let _ = writeln!(text, "Amendment {}", o.amendment_count);
    }
    if let Some(date) = &o.expected_on {
        let _ = writeln!(text, "Expected delivery: {date}");
    }
    for l in &o.lines {
        let _ = writeln!(
            text,
            "\n{}. {}\n{} {} × {} = {}\nTax: {}",
            l.line_number,
            l.description,
            l.quantity.normalize(),
            l.unit,
            bilibi_locale::unit_price(l.unit_price, o.minor_units),
            money(l.line_total),
            money(l.tax_amount)
        );
    }
    let _ = write!(
        text,
        "\nSubtotal: {}\nTax: {}",
        money(sums.subtotal),
        money(sums.tax)
    );
    if !sums.rounding.is_zero() {
        let _ = write!(text, "\nRounding: {}", money(sums.rounding));
    }
    let _ = write!(text, "\nTotal: {}", total(o));
    Ok(text)
}

fn total(o: &Order) -> String {
    format!(
        "{} {}",
        bilibi_locale::money(o.total, o.minor_units),
        o.currency_code
    )
}

/// The latest email of this version of the order, and whether any of them
/// may have reached the supplier: a later email that never left must not hide
/// an earlier one that might have.
#[derive(Default)]
pub(crate) struct Last {
    id: i64,
    pub pending: bool,
    pub tried: bool,
}
impl Last {
    pub fn label(&self) -> Option<&'static str> {
        if self.pending {
            Some(PENDING)
        } else if self.tried {
            Some(TRIED)
        } else if self.id > 0 {
            Some("The email was not sent, so review it and send it again.")
        } else {
            None
        }
    }
}
pub(crate) async fn last(sql: &impl GenericClient, tenant: i64, o: &Order) -> Result<Last> {
    let Some(row) = sql
        .query_opt(
            "SELECT job_id, bool_or(attempted) OVER () FROM supply_chain_purchasing_order_emails
         WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 AND amendment_count=$4
         ORDER BY job_id DESC LIMIT 1",
            &[&tenant, &o.company_id, &o.id, &o.amendment_count],
        )
        .await?
    else {
        return Ok(Last::default());
    };
    let id = row.try_get(0)?;
    Ok(Last {
        id,
        pending: unfinished(sql, tenant, &[id]).await?,
        tried: row.try_get(1)?,
    })
}

async fn unfinished(sql: &impl GenericClient, tenant: i64, jobs: &[i64]) -> Result<bool> {
    Ok(bilibi_queue::states(sql, tenant, jobs)
        .await?
        .iter()
        .any(|job| !job.state.terminal()))
}

/// Whether the order may be marked as sent by hand, for the review and the
/// write alike.
pub(crate) async fn check_manual_send(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    o: &Order,
) -> Result<std::result::Result<(), Refusal>> {
    if let Err(refusal) = crate::order_lifecycle::check_send(o) {
        return Ok(Err(refusal));
    }
    let last = match client.transaction() {
        Some(tx) => last(tx, tenant, o).await?,
        None => last(client.sql_client().await?, tenant, o).await?,
    };
    Ok(if last.pending {
        Err(Refusal::EmailPending)
    } else {
        Ok(())
    })
}

/// Refuses a change to an order that is leaving Bilibi at this moment. The
/// worker marks the attempt under the company lock, then calls the relay
/// without holding a connection (Queue and Mail both require that), so the
/// mark is what keeps the order as reviewed until it is recorded as sent.
pub(crate) async fn check_not_leaving(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    o: &Order,
) -> Result<std::result::Result<(), Refusal>> {
    if o.status != crate::OrderStatus::Approved {
        return Ok(Ok(()));
    }
    let (company, order) = (o.company_id, Some(o.id));
    let leaving = match client.transaction() {
        Some(tx) => leaving(tx, tenant, company, order, None).await?,
        None => leaving(client.sql_client().await?, tenant, company, order, None).await?,
    };
    Ok(if leaving {
        Err(Refusal::EmailPending)
    } else {
        Ok(())
    })
}

/// Whether an email of this order, or of any order of this supplier, was
/// handed to the relay and has not been answered yet.
pub(crate) async fn leaving(
    sql: &impl GenericClient,
    tenant: i64,
    company: i64,
    order: Option<i64>,
    supplier: Option<i64>,
) -> Result<bool> {
    let jobs: Vec<i64> = sql
        .query(
            "SELECT e.job_id FROM supply_chain_purchasing_order_emails e
             JOIN supply_chain_purchasing_orders o
               ON o.id=e.order_id AND o.tenant_id=e.tenant_id AND o.company_id=e.company_id
             WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.attempted AND o.status='approved'
               AND ($3::bigint IS NULL OR o.id=$3) AND ($4::bigint IS NULL OR o.supplier_id=$4)
             ORDER BY e.job_id DESC LIMIT 1000",
            &[&tenant, &company, &order, &supplier],
        )
        .await?
        .iter()
        .map(|row| Ok(row.try_get(0)?))
        .collect::<Result<_>>()?;
    unfinished(sql, tenant, &jobs).await
}

impl Delivery {
    async fn reaches(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        account: i64,
    ) -> Result<bool> {
        let other = match self
            .authentication
            .authenticate(sql, scope.tenant(), account, String::new())
            .await
        {
            Ok(other) => other,
            Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        };
        for key in [crate::VIEW, MANAGE_ORDERS] {
            match bilibi_company::authorize_work_target(sql, &other, company, key).await {
                Ok(_) => {}
                Err(Error::Forbidden | Error::NotFound) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    /// Where the supplier's answer goes: the work email of whoever sends the
    /// order, else of whoever created it while they still hold a desk and
    /// Purchasing order access at the order's company. `bilibi_user::standing`
    /// returns the account's work email, or its sign-in email when it has none;
    /// an address Core keeps only for sign-in (the reserved `.invalid` domain)
    /// can receive nothing, so it is skipped. `None` keeps the installation's
    /// own sender.
    async fn reply_address(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        o: &Order,
    ) -> Result<Option<ReplyTo>> {
        let mut seen = None;
        for user in [scope.user(), o.created_by_user_id] {
            if seen == Some(user) {
                continue;
            }
            seen = Some(user);
            if user != scope.user() && !self.reaches(sql, scope, o.company_id, user).await? {
                continue;
            }
            let bilibi_user::Standing::Live(account) =
                bilibi_user::standing(sql, scope.tenant(), user).await?
            else {
                continue;
            };
            if let Some(reply) = build_reply_to(&account.name, &account.email) {
                return Ok(Some(reply));
            }
        }
        Ok(None)
    }

    async fn compose(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        o: &Order,
        prior: &Last,
    ) -> Result<std::result::Result<Review, Refusal>> {
        let to = match recipient(o) {
            Ok(to) => to,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let lines = match details(o) {
            Ok(lines) => lines,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let buyer = bilibi_company::identity(sql, scope, o.company_id)
            .await?
            .ok_or(Error::NotFound)?;
        let supplier = o.supplier.as_ref().ok_or(Error::NotFound)?;
        // Packaged wording: what was reviewed is what is sent.
        let words = self.templates.platform_wording(
            TEMPLATE,
            &[
                ("buyer", Fact::Text(&buyer.display_name)),
                ("supplier", Fact::Text(&supplier.name)),
                ("number", Fact::Text(&o.order_number.to_string())),
            ],
        )?;
        let mut message = Message::text(
            to,
            words["subject"].clone(),
            format!("{}\n\n{lines}", words["intro"]),
        );
        let (reply_to, reply_to_name) = match self.reply_address(sql, scope, o).await? {
            Some(reply) => (Some(reply.address), reply.name),
            None => (None, None),
        };
        message.reply_to = reply_to;
        let facts = json!([
            o.company_id,
            o.id,
            revision(o),
            supplier.id,
            supplier.name,
            supplier.party_id,
            message.to[0].email,
            message.reply_to.as_ref().map(|a| a.email.as_str()),
            reply_to_name.as_deref(),
            message.subject,
            message.text
        ]);
        let digest = |s: String| -> String {
            Sha256::digest(s)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let fingerprint = digest(facts.to_string());
        let expected = digest(format!("{}:{fingerprint}", prior.id));
        Ok(Ok(Review {
            message,
            reply_to_name,
            total: total(o),
            expected,
            tried: prior.tried,
            fingerprint,
        }))
    }
    pub async fn review(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        o: &Order,
    ) -> Result<std::result::Result<Review, Refusal>> {
        if let Err(refusal) = crate::order_lifecycle::check_send(o) {
            return Ok(Err(refusal));
        }
        if self.mailer.ready_on(sql.client()).await.is_err() {
            return Ok(Err(Refusal::MailUnavailable));
        }
        let prior = last(sql, scope.tenant(), o).await?;
        if prior.pending {
            return Ok(Err(Refusal::EmailPending));
        }
        self.compose(sql, scope, o, &prior).await
    }
    pub async fn enqueue(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        o: &Order,
        review: Review,
    ) -> Result<()> {
        let tenant = scope.tenant();
        let (company, order, amendment) = (o.company_id, o.id, o.amendment_count);
        let id = self
            .queue
            .enqueue_for(tx, scope, WORKER, json!({"company":company,"order":order}))
            .await?
            .id();
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "INSERT INTO supply_chain_purchasing_order_emails
                 (tenant_id,company_id,order_id,job_id,fingerprint,amendment_count) VALUES ($1,$2,$3,$4,$5,$6)",
                    &[&tenant, &company, &order, &id, &review.fingerprint,&amendment],
                )
                .await?;
                Ok((
                    (),
                    vec![Change {
                        kind: TEMPLATE.into(),
                        id,
                        old: json!({}),
                        new: json!({"order_id":order,"attempted":false}),
                    }],
                ))
            })
        })
        .await
    }
}

impl Handler for Delivery {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            match self
                .run(
                    db,
                    execution,
                    args["company"].as_i64().unwrap_or_default(),
                    args["order"].as_i64().unwrap_or_default(),
                )
                .await
            {
                Ok(()) => Outcome::Completed,
                Err(Error::Conflict | Error::NotFound | Error::Forbidden | Error::Unauthorized) => {
                    Outcome::Cancel("order_email_refused")
                }
                Err(_) => Outcome::Retry("order_email_failed"),
            }
        })
    }
}
impl Delivery {
    async fn run(&self, db: &mut Db, execution: &Execution, company: i64, id: i64) -> Result<()> {
        let scope = execution.scope().ok_or(Error::Unauthorized)?;
        let tenant = scope.tenant();
        let job = execution.job_id;
        let mut tx = execution
            .begin(
                db.get_mut().await?,
                "supply_chain.purchasing.order_email.dispatch",
            )
            .await?;
        if !crate::agent_operations::guard::open(&mut tx, scope, company, MANAGE_ORDERS).await? {
            return Err(Error::Forbidden);
        }
        // The lock can be a long wait: a permission taken away meanwhile
        // stops the email.
        crate::authorize(tx.sql(), scope, company, crate::VIEW).await?;
        crate::authorize(tx.sql(), scope, company, MANAGE_ORDERS).await?;
        let order = crate::orders::get(tx.sql(), scope, company, id)
            .await?
            .ok_or(Error::NotFound)?;
        crate::order_lifecycle::check_send(&order).map_err(|_| Error::Conflict)?;
        let prior = last(tx.sql(), tenant, &order).await?;
        if prior.id != job || self.mailer.ready_on(tx.sql().client()).await.is_err() {
            return Err(Error::Conflict);
        }
        let review = self
            .compose(tx.sql(), scope, &order, &prior)
            .await?
            .map_err(|_| Error::Conflict)?;
        // Claim once *before* SMTP. A crash after handoff is ambiguous, so
        // even an operator retry of this job must not send another copy.
        // From this commit until the job ends, `leaving` keeps the order and
        // the supplier's address as they are.
        tx.mutate(move |sql| {
            Box::pin(async move {
                let count = sql
                    .execute(
                        "UPDATE supply_chain_purchasing_order_emails SET attempted=true
                 WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 AND job_id=$4
                    AND fingerprint=$5 AND NOT attempted",
                        &[&tenant, &company, &id, &job, &review.fingerprint],
                    )
                    .await?;
                if count != 1 {
                    return Err(Error::Conflict);
                }
                Ok((
                    (),
                    vec![Change {
                        kind: TEMPLATE.into(),
                        id: job,
                        old: json!({"order_id":id,"attempted":false}),
                        new: json!({"order_id":id,"attempted":true}),
                    }],
                ))
            })
        })
        .await?;
        tx.commit().await?;
        // Nothing after the claim may be retried.
        self.hand_over(db, execution, &order, &review.message)
            .await
            .map_err(|_| Error::Conflict)
    }

    async fn hand_over(
        &self,
        db: &mut Db,
        execution: &Execution,
        order: &Order,
        message: &Message,
    ) -> Result<()> {
        let scope = execution.scope().ok_or(Error::Unauthorized)?;
        let (company, id) = (order.company_id, order.id);
        self.mailer
            .deliver_for(db, scope.tenant(), message)
            .await
            .map_err(|_| Error::Conflict)?;

        // Never mark a later amendment sent for the earlier message.
        let mut tx = execution
            .begin(db.get_mut().await?, "supply_chain.purchasing.order.send")
            .await?;
        if !crate::agent_operations::guard::open(&mut tx, scope, company, MANAGE_ORDERS).await? {
            return Err(Error::Forbidden);
        }
        let current = crate::orders::get(tx.sql(), scope, company, id)
            .await?
            .ok_or(Error::NotFound)?;
        if current.amendment_count != order.amendment_count {
            return Err(Error::Conflict);
        }
        let before = crate::order_events::before(&tx, company, id).await?;
        let saved = crate::order_lifecycle::send(&mut tx, scope, company, id, true).await?;
        if !matches!(saved, crate::Outcome::Saved(_)) {
            return Err(Error::Conflict);
        }
        crate::order_events::publish(&self.events, &mut tx, company, before, &saved).await?;
        tx.commit().await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_internal_sign_in_cannot_take_replies() {
        assert!(super::sign_in_only("abc123@company.invalid"));
        assert!(super::sign_in_only("ABC@Company.INVALID"));
        assert!(!super::sign_in_only("ada@example.test"));
        assert!(!super::sign_in_only("ada@invalid.example"));
    }

    #[test]
    fn reply_to_keeps_trimmed_display_name_only_when_used() {
        let named = super::build_reply_to("  Ada Tan  ", " ada@example.test ").unwrap();
        assert_eq!(named.address.email, "ada@example.test");
        assert_eq!(named.name.as_deref(), Some("Ada Tan"));

        let blank = super::build_reply_to("   ", "ada@example.test").unwrap();
        assert_eq!(blank.address.email, "ada@example.test");
        assert_eq!(blank.name, None);

        let rejected = super::build_reply_to("Ada\r\nTan", "ada@example.test").unwrap();
        assert_eq!(rejected.address.email, "ada@example.test");
        assert_eq!(rejected.name, None);

        assert!(super::build_reply_to("Bot", "bot@company.invalid").is_none());
    }
}
