//! Outcome notifications for purchase requests and orders, the company
//! approver lookup shared with the delivery portal, and the Workflow adapter
//! helpers shared by purchase-order, purchase-request and purchase-return approval.
//!
//! Requests and orders share the Workflow inbox:
//! with no published rule they complete in one step and notify nobody; with a
//! published rule Base Workflow owns approver notifications and `/workflow/approvals`.
//! Purchasing notifies the submitter when someone else rejects, returns or
//! cancels a submitted document, and notifies order approvers when a supplier
//! or forwarder submits a delivery notice or freight bill. A submitted
//! notice also reaches the receiving team (`delivery_events`).
use crate::contributions::{ORDERS_PATH, REQUESTS_PATH};
use crate::{Order, Request, VIEW};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_notifications::{Notice, NotificationBoundary, MAX_RECIPIENTS};
use bilibi_tenancy::{Authentication, Scope};
use std::sync::{Arc, OnceLock};

pub(crate) mod adapters;
pub(crate) mod lines;

/// Capability holders or roles read at a time.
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
}

/// One request or order as a notice names it.
pub(crate) struct Document {
    kind: Kind,
    id: i64,
    number: i64,
    submitter: Option<i64>,
}
impl Document {
    pub(crate) fn request(request: &Request) -> Self {
        Self {
            kind: Kind::Request,
            id: request.id,
            number: request.request_number,
            submitter: request.submitted_by_user_id,
        }
    }
    pub(crate) fn order(order: &Order) -> Self {
        Self {
            kind: Kind::Order,
            id: order.id,
            number: order.order_number,
            submitter: order.submitted_by_user_id,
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

/// Candidates for `capability` in `company`. Survey staff roles across all
/// pages to include people who work there through All desks, even when
/// the actor is working elsewhere.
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
    let owners: Vec<i64> = bilibi_company::list_tenant_company_ids(tx.sql(), scope)
        .await?
        .into_iter()
        .map(|id| id.get())
        .collect();
    let mut after = 0;
    loop {
        let page = bilibi_authz::role_page(tx.sql(), scope, after, PAGE).await?;
        let Some(last) = page.last() else {
            break;
        };
        let ids: Vec<_> = page.iter().map(|role| role.id).collect();
        let roles = bilibi_authz::filter_staff_role_ids(tx.sql(), scope, &ids).await?;
        for (role, (grant_all, granted)) in
            bilibi_authz::roles::grants_of(tx.sql(), scope, &roles).await?
        {
            if grant_all || granted.iter().any(|(key, _)| key == capability) {
                if let Some(details) =
                    bilibi_authz::roles::get(tx.sql(), scope, &owners, role).await?
                {
                    people.extend(details.principals);
                }
            }
        }
        if page.len() < PAGE as usize {
            break;
        }
        after = last.id;
    }
    people.sort_unstable();
    people.dedup();
    Ok(people)
}

/// The live staff who hold `capability` and [`VIEW`] in `company` and have it
/// in their reach, at most [`MAX_RECIPIENTS`].
pub(crate) async fn approvers(
    authentication: &Authentication,
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<Vec<i64>> {
    holders(authentication, tx, scope, company, capability, true).await
}

/// The receiving team of the buying company: the live staff who may receive
/// goods against its orders ([`crate::RECEIVE_ORDERS`]) and have it in their
/// reach, at most [`MAX_RECIPIENTS`]. The Warehouse job holds it without
/// [`VIEW`], so that is not asked for.
pub(crate) async fn receivers(
    authentication: &Authentication,
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
) -> Result<Vec<i64>> {
    holders(
        authentication,
        tx,
        scope,
        company,
        crate::RECEIVE_ORDERS,
        false,
    )
    .await
}

async fn holders(
    authentication: &Authentication,
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    capability: &str,
    with_view: bool,
) -> Result<Vec<i64>> {
    let mut people = Vec::new();
    for page in candidates(tx, scope, company, capability)
        .await?
        .chunks(PAGE as usize)
    {
        let live = authentication.live_staff(tx.sql(), scope, page).await?;
        if live.is_empty() {
            continue;
        }
        let effective = bilibi_authz::effective_capabilities_in_company_many(
            tx.sql(),
            scope,
            &live,
            Some(company),
        )
        .await?;
        let eligible: Vec<i64> = live
            .into_iter()
            .zip(effective)
            .filter_map(|(account, effective)| {
                (effective.allowed.contains(capability)
                    && (!with_view || effective.allowed.contains(VIEW))
                    && (capability != crate::CONFIRM_DIRECT
                        || effective.allowed.contains(crate::MANAGE_ORDERS)))
                .then_some(account)
            })
            .collect();
        if eligible.is_empty() {
            continue;
        }
        let reached = bilibi_company::authorize_work_targets(
            tx.sql(),
            authentication,
            scope,
            company,
            capability,
            &eligible,
        )
        .await?;
        for (account, result) in eligible.into_iter().zip(reached) {
            match result {
                Ok(()) => {
                    people.push(account);
                    if people.len() == MAX_RECIPIENTS {
                        return Ok(people);
                    }
                }
                Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(people)
}

/// Ask those who can actually open and confirm this draft. This is an
/// invitation to review, never a decision or a synthetic Workflow approval.
pub(crate) async fn ask_for_confirmation(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    order: &Order,
) -> Result<bool> {
    let services = bound()?;
    let mut people = approvers(
        &services.authentication,
        tx,
        scope,
        order.company_id,
        crate::CONFIRM_DIRECT,
    )
    .await?;
    people.retain(|&user| user != scope.user());
    let people = services.notifications.eligible(tx, &people).await?;
    if people.is_empty() {
        return Ok(false);
    }
    let supplier = crate::suppliers::get(
        tx.sql(),
        scope.tenant(),
        order.company_id,
        order.supplier_id,
    )
    .await?
    .ok_or(Error::NotFound)?;
    let detail = format!(
        "{} · {} {}",
        supplier.name,
        order.currency_code,
        bilibi_locale::money(order.total, order.minor_units)
    );
    let notice = Document::order(order).notice("needs confirmation", &scope.user_name, &detail);
    services
        .notifications
        .notify(tx, scope, &people, &notice)
        .await?;
    Ok(true)
}

/// A missing rule used to let every preparer confirm spend. Keep direct
/// confirmation available only by explicit grant. Preview, submission and
/// line amendments all resolve their policy here on their own transaction.
pub(crate) async fn submission_policy(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &bilibi_tenancy::Scope,
    company: i64,
    case: &str,
) -> bilibi_database::Result<i64> {
    match submission(sql, scope, company, case).await? {
        Submission::Workflow(id) => Ok(id),
        Submission::Direct => Ok(0),
        Submission::Ask => Err(Error::Forbidden),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    Direct,
    Workflow(i64),
    Ask,
}

pub(crate) async fn submission(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company: i64,
    case: &str,
) -> Result<Submission> {
    if let Some((id, _)) = crate::request_approval::engine()?
        .optional_approval_submission_policy_on(sql, scope, case, company)
        .await?
    {
        return Ok(Submission::Workflow(id));
    }
    match crate::authorize(sql, scope, company, crate::CONFIRM_DIRECT).await {
        Ok(()) => Ok(Submission::Direct),
        Err(Error::Forbidden) => Ok(Submission::Ask),
        Err(error) => Err(error),
    }
}
