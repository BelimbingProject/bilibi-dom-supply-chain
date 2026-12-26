//! Who is told when a purchase request waits for approval, and when a
//! request or order is sent back.
//!
//! Submitting a request with no approval rule published notifies the people
//! who may approve it, never the submitter, and puts the request on the bell
//! until someone decides. A purchase order is not on that bell. With no
//! published rule it is confirmed and tells nobody. With a rule, Workflow
//! notifies the approvers. Sending a request or order back, rejecting it or
//! cancelling it tells the submitter why. When a request is under approval
//! rules, Workflow notifies the approvers and lists the approval, so only
//! the outcome is told here.
use crate::contributions::{ORDERS_PATH, REQUESTS_PATH};
use crate::{Order, Request, APPROVE_ORDERS, APPROVE_REQUESTS, VIEW};
use bilibi_database::{Db, Error, MutationTransaction, Result};
use bilibi_notifications::{
    Notice, NotificationBoundary, TodoBatch, TodoFuture, TodoItem, TodoQuery, TodoRole, TodoSource,
    MAX_RECIPIENTS,
};
use bilibi_tenancy::{Authentication, NamedOrganisation, Scope};
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// The list filter value the To do "All" link opens: what waits for the reader.
pub(crate) const TO_APPROVE: &str = "to_approve";
/// Rows the bell shows, and the most it counts before saying `N+`.
const TODO_ROWS: i64 = 5;
const TODO_COUNT: i64 = 99;
/// Capability holders read at a time.
const PAGE: i64 = 100;

struct Bound {
    authentication: Arc<Authentication>,
    notifications: Arc<NotificationBoundary>,
}
static BOUND: OnceLock<Bound> = OnceLock::new();

/// Called once, by the facade's service factory: the lifecycle writes run
/// from static AI Connect handlers too, which have no service argument.
pub(crate) fn bind(
    authentication: Arc<Authentication>,
    notifications: Arc<NotificationBoundary>,
) -> bilibi_module_registry::Result<()> {
    notifications.register_todos(Arc::new(Waiting(Kind::Request)))?;
    BOUND
        .set(Bound {
            authentication,
            notifications,
        })
        .map_err(|_| {
            bilibi_module_registry::RegistryError::Service(
                "duplicate purchasing approvals binding".into(),
            )
        })
}

#[derive(Clone, Copy)]
enum Kind {
    Request,
    Order,
}
impl Kind {
    fn capability(self) -> &'static str {
        match self {
            Self::Request => APPROVE_REQUESTS,
            Self::Order => APPROVE_ORDERS,
        }
    }
    fn name(self, number: i64) -> String {
        match self {
            Self::Request => format!("Purchase request {number}"),
            Self::Order => format!("Purchase order {number}"),
        }
    }
    fn path(self) -> &'static str {
        match self {
            Self::Request => REQUESTS_PATH,
            Self::Order => ORDERS_PATH,
        }
    }
    /// The oldest first, at most one more than the bell counts. `$1` tenant,
    /// `$2` companies, `$3` reader, `$4` counted, `$5` shown, `$6` earliest submission.
    fn waiting(self) -> &'static str {
        match self {
            Self::Request => {
                "WITH waiting AS ( \
                   SELECT id,company_id,request_number,title,submitted_at \
                   FROM supply_chain_purchasing_requests \
                   WHERE tenant_id=$1 AND company_id=ANY($2) AND status='submitted' \
                     AND approval_request_id IS NULL AND submitted_by_user_id<>$3 \
                     AND ($6::timestamp IS NULL OR submitted_at >= $6) \
                   ORDER BY submitted_at,id LIMIT $4) \
                 SELECT id,company_id,request_number,title,count(*) OVER (),submitted_at \
                 FROM waiting ORDER BY submitted_at,id LIMIT $5"
            }
            Self::Order => {
                "WITH waiting AS ( \
                   SELECT id,company_id,order_number,supplier_id,submitted_at \
                   FROM supply_chain_purchasing_orders \
                   WHERE tenant_id=$1 AND company_id=ANY($2) AND status='submitted' \
                     AND submitted_by_user_id<>$3 \
                     AND ($6::timestamp IS NULL OR submitted_at >= $6) \
                   ORDER BY submitted_at,id LIMIT $4) \
                 SELECT w.id,w.company_id,w.order_number,s.name,count(*) OVER (),w.submitted_at \
                 FROM waiting w JOIN supply_chain_purchasing_suppliers s \
                   ON s.id=w.supplier_id AND s.company_id=w.company_id \
                 ORDER BY w.submitted_at,w.id LIMIT $5"
            }
        }
    }
}

/// One request or order as a notice names it.
pub(crate) struct Document {
    kind: Kind,
    id: i64,
    number: i64,
    company: i64,
    submitter: Option<i64>,
    /// What it is about: the title or supplier, and the money when it has any.
    about: String,
}
impl Document {
    pub(crate) fn request(request: &Request) -> Self {
        let total = request.estimated_total();
        Self {
            kind: Kind::Request,
            id: request.id,
            number: request.request_number,
            company: request.company_id,
            submitter: request.submitted_by_user_id,
            about: match &request.currency_code {
                Some(code) if !total.is_zero() => format!(
                    "{}, {} {code}",
                    request.title,
                    bilibi_locale::money(total, request.minor_units)
                ),
                _ => request.title.clone(),
            },
        }
    }
    pub(crate) fn order(order: &Order) -> Self {
        Self {
            kind: Kind::Order,
            id: order.id,
            number: order.order_number,
            company: order.company_id,
            submitter: order.submitted_by_user_id,
            about: format!(
                "{}, {} {}",
                order.supplier.as_ref().map_or("", |s| s.name.as_str()),
                bilibi_locale::money(order.total, order.minor_units),
                order.currency_code
            ),
        }
    }
    fn notice(&self, happened: &str, who: &str, detail: &str) -> Notice {
        let body = if detail.is_empty() {
            format!("By {who}")
        } else {
            format!("{who}: {detail}")
        };
        Notice::new(format!("{} {happened}", self.kind.name(self.number)))
            .kind("supply_chain.purchasing.approval")
            .body(body.chars().take(2000).collect::<String>())
            .url(format!("{}/{}", self.kind.path(), self.id))
            .icon("check")
    }
}

fn bound() -> Result<&'static Bound> {
    BOUND.get().ok_or(Error::Internal)
}

/// Tells the approvers, in the submission's own transaction.
pub(crate) async fn submitted(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    document: &Document,
) -> Result<()> {
    let bound = bound()?;
    let mut people = approvers(
        &bound.authentication,
        tx,
        scope,
        document.company,
        document.kind.capability(),
    )
    .await?;
    people.retain(|person| Some(*person) != document.submitter);
    let people = bound.notifications.eligible(tx, &people).await?;
    if people.is_empty() {
        return Ok(());
    }
    let notice = document.notice("needs your approval", &scope.user_name, &document.about);
    bound
        .notifications
        .notify(tx, scope, &people, &notice)
        .await
}

/// Takes a decided document off the approvers' bells. `document` is as it
/// was before the decision, which may clear its submitter.
pub(crate) async fn decided(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    document: &Document,
) -> Result<()> {
    let bound = bound()?;
    let mut people = candidates(tx, scope, document.company, document.kind.capability()).await?;
    people.push(scope.user());
    bound.notifications.todos_changed_for(tx, &people)
}

/// Tells the submitter that someone else sent it back, rejected or cancelled
/// it, with the reason. `document` is as it was before that.
pub(crate) async fn refused(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    document: &Document,
    happened: &str,
    reason: &str,
) -> Result<()> {
    let Some(submitter) = document.submitter.filter(|id| *id != scope.user()) else {
        return Ok(());
    };
    let bound = bound()?;
    let people = bound.notifications.eligible(tx, &[submitter]).await?;
    if people.is_empty() {
        return Ok(());
    }
    let notice = document.notice(happened, &scope.user_name, reason.trim());
    bound
        .notifications
        .notify(tx, scope, &people, &notice)
        .await
}

/// Everyone who may hold `capability` in `company`, unproven. The holder read
/// sees company roles of the actor's desk only, so the company's desks and
/// the holders of every staff role that grants it are read beside it.
async fn candidates(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<Vec<i64>> {
    let mut people: Vec<i64> =
        bilibi_user::UserService::list_company_accounts_on(tx.sql(), scope, company)
            .await?
            .into_iter()
            .map(|account| account.id)
            .collect();
    let mut after = 0_i64;
    loop {
        let holders = bilibi_authz::holder_page(tx.sql(), scope, after, capability, PAGE).await?;
        let next = holders
            .last()
            .copied()
            .filter(|_| holders.len() == PAGE as usize);
        people.extend(holders);
        let Some(next) = next else {
            break;
        };
        after = next;
    }
    let roles: Vec<i64> = bilibi_authz::staff_roles(tx.sql(), scope)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let owners: Vec<i64> = bilibi_company::list_tenant_company_ids(tx.sql(), scope)
        .await?
        .into_iter()
        .map(|id| id.get())
        .collect();
    for (role, (grant_all, granted)) in
        bilibi_authz::roles::grants_of(tx.sql(), scope, &roles).await?
    {
        if grant_all || granted.iter().any(|(key, _)| key == capability) {
            if let Some(details) = bilibi_authz::roles::get(tx.sql(), scope, &owners, role).await? {
                people.extend(details.principals);
            }
        }
    }
    people.sort_unstable();
    people.dedup();
    Ok(people)
}

/// The live staff who hold `capability` and [`VIEW`] in `company`, at most
/// [`MAX_RECIPIENTS`].
pub(crate) async fn approvers(
    authentication: &Authentication,
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<Vec<i64>> {
    let mut people = Vec::new();
    for page in candidates(tx, scope, company, capability)
        .await?
        .chunks(PAGE as usize)
    {
        for account in authentication.live_staff(tx.sql(), scope, page).await? {
            let effective = bilibi_authz::effective_capabilities_in_company(
                tx.sql(),
                scope,
                account,
                Some(company),
            )
            .await?;
            if effective.allowed.contains(capability) && effective.allowed.contains(VIEW) {
                people.push(account);
                if people.len() == MAX_RECIPIENTS {
                    return Ok(people);
                }
            }
        }
    }
    Ok(people)
}

/// The companies whose documents `scope` may read and approve now. An
/// archived company takes no decision.
pub(crate) async fn companies(
    client: &dyn bilibi_tenancy::ReadClient,
    scope: &Scope,
    capability: &str,
) -> Result<Vec<NamedOrganisation>> {
    let mut approve = bilibi_company::work_companies(client, scope, &[capability]).await?;
    approve.retain(|company| !company.archived);
    if approve.is_empty() {
        return Ok(approve);
    }
    let view = bilibi_company::work_companies(client, scope, &[VIEW]).await?;
    approve.retain(|company| view.iter().any(|seen| seen.id == company.id));
    Ok(approve)
}

/// The bell's To do for purchase requests the reader may decide, oldest first.
/// Purchase orders are not registered on this bell.
struct Waiting(Kind);
impl TodoSource for Waiting {
    fn key(&self) -> &'static str {
        match self.0 {
            Kind::Request => "supply_chain.purchasing.requests",
            Kind::Order => "supply_chain.purchasing.orders",
        }
    }
    fn role(&self) -> TodoRole {
        TodoRole::Decide
    }
    fn label(&self) -> &'static str {
        match self.0 {
            Kind::Request => "Purchase requests to approve",
            Kind::Order => "Purchase orders to approve",
        }
    }
    fn read<'a>(&'a self, db: &'a mut Db, scope: &'a Scope, query: TodoQuery) -> TodoFuture<'a> {
        Box::pin(async move {
            if scope.principal().is_some() {
                return Err(Error::Forbidden);
            }
            let kind = self.0;
            let client = db.get().await?;
            let companies = companies(&**client, scope, kind.capability()).await?;
            let ids: Vec<i64> = companies
                .iter()
                .map(|company| company.id.get())
                .filter(|id| query.company_id.is_none_or(|wanted| wanted == *id))
                .collect();
            if ids.is_empty() {
                return Err(Error::Forbidden);
            }
            // PostgreSQL stores microseconds. Rounding down could include an earlier submission.
            let since = query
                .since
                .map(|at| {
                    at.round(
                        TimestampRound::new()
                            .smallest(Unit::Microsecond)
                            .mode(RoundMode::Ceil),
                    )
                    .map(SystemTime::from)
                })
                .transpose()
                .map_err(|_| Error::Invalid)?;
            let rows = client
                .query(
                    kind.waiting(),
                    &[
                        &scope.tenant(),
                        &ids,
                        &scope.user(),
                        &(TODO_COUNT + 1),
                        &if query.counts_only { 1_i64 } else { TODO_ROWS },
                        &since,
                    ],
                )
                .await?;
            // Each row carries the whole count.
            let count: i64 = rows.first().map_or(0, |row| row.get(4));
            let mut batch = TodoBatch {
                count: count.min(TODO_COUNT) as usize,
                more: count > TODO_COUNT,
                ..Default::default()
            };
            if query.counts_only || count == 0 {
                return Ok(batch);
            }
            let filter = query
                .company_id
                .map(|id| id.to_string())
                .unwrap_or_default();
            batch.see_all = Some(format!(
                "{}?status={TO_APPROVE}&company={filter}",
                kind.path()
            ));
            for row in rows {
                let id: i64 = row.get(0);
                let company: i64 = row.get(1);
                // Each company numbers its own documents.
                let of = companies
                    .iter()
                    .filter(|_| companies.len() > 1)
                    .find(|named| named.id.get() == company)
                    .map_or(String::new(), |named| format!(" ({})", named.name));
                batch.items.push(TodoItem {
                    title: format!("{}{of}: {}", kind.name(row.get(2)), row.get::<_, String>(3)),
                    url: format!("{}/{id}", kind.path()),
                    record_kind: match kind {
                        Kind::Request => "supply_chain/purchasing.request",
                        Kind::Order => "supply_chain/purchasing.order",
                    }
                    .into(),
                    record_id: id.to_string(),
                    company_id: Some(company),
                    reason: "Waiting for your approval".into(),
                    since: Timestamp::try_from(row.try_get::<_, SystemTime>(5)?)
                        .map_err(|_| Error::Internal)?,
                    due_at: None,
                    amount: None,
                    next: None,
                });
            }
            Ok(batch)
        })
    }
}
