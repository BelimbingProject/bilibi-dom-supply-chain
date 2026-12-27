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
inventory::submit! { Contribution::new(bilibi_templates::CATALOGUE, TEMPLATE, SOURCE, &Template {
    key:TEMPLATE, label:"Purchase order email", audience:Audience::Anyone, outputs:&[Output::PlainText],
    slots:&[Slot::subject(),Slot::text("intro","Opening line")],
    variables:&[
        Variable::text("buyer","Buyer","Buyer", &["subject","intro"]),
        Variable::text("number","Order number","123", &["subject","intro"]),
        Variable::text("supplier","Supplier","Supplier", &["intro"]),
    ],
    base_language:"en",defaults:&[DefaultText{language:"en",version:"1",slots:&[
        ("subject","Purchase order #{{number}} from {{buyer}}"),
        ("intro","{{supplier}}, please confirm purchase order #{{number}} from {{buyer}}."),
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
}
pub(crate) static DELIVERY: OnceLock<Arc<Delivery>> = OnceLock::new();

pub(crate) struct Review {
    pub message: Message,
    pub expected: String,
    fingerprint: String,
}

pub(crate) fn recipient(order: &Order) -> std::result::Result<Address, Refusal> {
    let supplier = order.supplier.as_ref().ok_or(Refusal::SupplierNotFound)?;
    if !supplier.active {
        return Err(Refusal::SupplierInactive);
    }
    Address::new(None, supplier.email.as_deref().unwrap_or_default())
        .map_err(|_| Refusal::SupplierEmail)
}

fn details(o: &Order) -> String {
    use std::fmt::Write;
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
            l.unit_price.normalize(),
            l.line_total,
            l.tax_amount
        );
    }
    let _ = write!(
        text,
        "\nSubtotal: {}\nTax: {}\nTotal: {} {}",
        o.subtotal, o.tax_total, o.total, o.currency_code
    );
    text
}

#[derive(Default)]
pub(crate) struct Last {
    id: i64,
    pub pending: bool,
    attempted: bool,
}
impl Last {
    pub fn label(&self) -> Option<&'static str> {
        if self.pending {
            Some("Queued")
        } else if self.attempted {
            Some("Check with the supplier before sending again.")
        } else if self.id > 0 {
            Some("Review the order to retry the failed email.")
        } else {
            None
        }
    }
}
pub(crate) async fn last(sql: &impl GenericClient, tenant: i64, o: &Order) -> Result<Last> {
    let Some(row) = sql
        .query_opt(
            "SELECT job_id, attempted FROM supply_chain_purchasing_order_emails
         WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 AND amendment_count=$4
         ORDER BY job_id DESC LIMIT 1",
            &[&tenant, &o.company_id, &o.id, &o.amendment_count],
        )
        .await?
    else {
        return Ok(Last::default());
    };
    let id = row.get(0);
    let pending = bilibi_queue::states(sql, tenant, &[id])
        .await?
        .first()
        .is_some_and(|s| !s.state.terminal());
    Ok(Last {
        id,
        pending,
        attempted: row.get(1),
    })
}

impl Delivery {
    async fn compose(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        o: &Order,
        to: Address,
        prior: i64,
    ) -> Result<Review> {
        let buyer = bilibi_company::identity(sql, scope, o.company_id)
            .await?
            .ok_or(Error::NotFound)?;
        let supplier = o.supplier.as_ref().ok_or(Error::NotFound)?;
        let number = o.order_number.to_string();
        let words = self
            .templates
            .wording(
                sql,
                scope,
                TEMPLATE,
                Some(buyer.id),
                "en",
                (
                    &[
                        ("buyer", Fact::Text(&buyer.display_name)),
                        ("supplier", Fact::Text(&supplier.name)),
                        ("number", Fact::Text(&number)),
                    ],
                    &[],
                ),
            )
            .await?;
        let message = Message::text(
            to,
            words["subject"].clone(),
            format!("{}\n\n{}", words["intro"], details(o)),
        );
        let facts = json!([
            o.company_id,
            o.id,
            revision(o),
            supplier.id,
            supplier.name,
            supplier.party_id,
            message.to[0].email,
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
        let expected = digest(format!("{prior}:{fingerprint}"));
        Ok(Review {
            message,
            expected,
            fingerprint,
        })
    }
    pub async fn review(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        o: &Order,
    ) -> Result<std::result::Result<Review, Refusal>> {
        if let Err(r) = crate::order_lifecycle::check_send(o) {
            return Ok(Err(r));
        }
        let to = match recipient(o) {
            Ok(to) => to,
            Err(r) => return Ok(Err(r)),
        };
        if self.mailer.ready_on(sql.client()).await.is_err() {
            return Ok(Err(Refusal::MailUnavailable));
        }
        let prior = last(sql, scope.tenant(), o).await?;
        if prior.pending {
            return Ok(Err(Refusal::EmailPending));
        }
        Ok(Ok(self.compose(sql, scope, o, to, prior.id).await?))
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
        let order = crate::orders::get(tx.sql(), scope, company, id)
            .await?
            .ok_or(Error::NotFound)?;
        crate::order_lifecycle::check_send(&order).map_err(|_| Error::Conflict)?;
        let prior = last(tx.sql(), tenant, &order).await?;
        if prior.id != job || prior.attempted {
            return Err(Error::Conflict);
        }
        let address = recipient(&order).map_err(|_| Error::Conflict)?;
        let review = self.compose(tx.sql(), scope, &order, address, job).await?;
        // Claim once *before* SMTP. A crash after handoff is ambiguous, so
        // even an operator retry of this job must not send another copy.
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
        self.mailer
            .deliver_for(db, tenant, &review.message)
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
        if revision(&current) != revision(&order) {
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
