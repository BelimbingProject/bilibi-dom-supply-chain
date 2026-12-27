//! Optional purchase-return approval on Platform `base/workflow` (ADR 15).
//!
//! With no published rule for the company, an authorized buyer posts a draft
//! (or unlinked submitted) purchase return in one step, recorded under their
//! account. When a rule is published on `/workflow/approval-rules`, submission
//! opens a Workflow round and final approval, rejection or recall commits
//! inside Workflow's own mutation transaction.
use crate::{
    money, orders, returns, GoodsReturn, Order, ReturnStatus, APPROVE_ORDERS, CONFIGURE,
    MANAGE_ORDERS, MODULE, VIEW,
};
use bilibi_authz::SystemAuthentication;
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_events::Events;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::{AccountIdentity, Authentication, Scope};
use bilibi_workflow::{
    ApprovalAccess, ApprovalAdapter, ApprovalCase, ApprovalDecisionAction, ApprovalIdentities,
    ApprovalMode, ApprovalOutcome, ApprovalPolicy, ApprovalSeat, ApprovalSelector, ApprovalStage,
    ApprovalSubject, ApprovalSummary, Contribution as WorkflowContribution, Engine, Load,
    Operation, OwnerFuture, Request as Move, Subject, SubjectAdapter, CONTRIBUTIONS,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use tokio_postgres::Transaction;

/// Workflow subject key and approval case key for purchase returns.
pub const SUBJECT: &str = "supply_chain.purchase_return";
pub const CASE: &str = "supply_chain.purchase_return";
pub const DECIDE: &str = "supply_chain.purchase_return.decide";
pub const DECIDE_CONTRACT: &str = "supply_chain.purchasing.return.approval.decide";
pub const POLICY_CONTRACT: &str = "supply_chain.purchasing.return.approval.rules";
pub const RECALL_CONTRACT: &str = "supply_chain.purchasing.return.approval.recall";
pub const DELEGATION_CONTRACT: &str = "supply_chain.purchasing.return.approval.delegate";
pub const REVOKE_CONTRACT: &str = "supply_chain.purchasing.return.approval.revoke";
pub const REVIEW_CONTRACT: &str = "supply_chain.purchasing.return.approval.review";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

pub(crate) const PURCHASE_RETURN_CASE: ApprovalCase = ApprovalCase {
    key: CASE,
    label: "Purchase return",
    subject: SUBJECT,
    process: CASE,
    decisions: &[ApprovalDecisionAction {
        label: "Purchase return approval",
        key: DECIDE,
        capability: APPROVE_ORDERS,
        contract: DECIDE_CONTRACT,
    }],
    default_policy,
    recall_capability: MANAGE_ORDERS,
    delegation_capability: APPROVE_ORDERS,
    policy_capability: crate::MANAGE_APPROVAL_RULES,
    review_capability: CONFIGURE,
    policy_contract: POLICY_CONTRACT,
    recall_contract: RECALL_CONTRACT,
    delegation_contract: DELEGATION_CONTRACT,
    revoke_contract: REVOKE_CONTRACT,
    review_contract: REVIEW_CONTRACT,
    // Totals are display values only. No return fact can route an approval.
    facts: &[],
    relationships: &[],
    required_capabilities: &[APPROVE_ORDERS],
    distinct_stages: true,
    approval_reason: false,
    reason_characters: 500,
    reason_bytes: 2000,
    allow_preparer: false,
    delegation: false,
    forbid_impersonation: false,
    step_up: None,
};

// Base requires both cover contract names for every case. This case
// disallows cover in the policy and refuses Delegate access as well.
bilibi_workflow::declare_approval_case!(
    contracts,
    "supply_chain/purchasing",
    PURCHASE_RETURN_CASE,
    policy: "supply_chain.purchasing.return.approval.rules",
    recall: "supply_chain.purchasing.return.approval.recall",
    delegation: "supply_chain.purchasing.return.approval.delegate",
    revoke: "supply_chain.purchasing.return.approval.revoke",
    review: "supply_chain.purchasing.return.approval.review",
    step_up: &[],
    decision_input: || json!({"type": "object", "properties": {}}),
    decisions: [(
        DECISION,
        "supply_chain.purchasing.return.approval.decide",
        "supply_chain.purchase_return.decide",
        "supply-chain.purchasing.orders.approve"
    )]
);

/// Default single-stage approval policy for purchase returns. Published only
/// when an administrator saves rules on `/workflow/approval-rules` or via the
/// `supply_chain.purchasing.return.approval.rules` operation.
pub fn default_return_approval_rules() -> ApprovalPolicy {
    default_policy(&PURCHASE_RETURN_CASE)
}

fn default_policy(case: &ApprovalCase) -> ApprovalPolicy {
    ApprovalPolicy {
        stages: vec![ApprovalStage {
            key: "approval".into(),
            label: "Approval".into(),
            mode: ApprovalMode::All,
            seats: vec![ApprovalSeat {
                key: "approver".into(),
                label: "Approver".into(),
                capability: case.decisions[0].capability.into(),
                selector: ApprovalSelector::Capability,
                delegation: false,
                reminder_hours: Some(24),
                escalation_hours: None,
                escalation: None,
            }],
        }],
        rules: vec![],
        distinct_stages: case.distinct_stages,
        approval_reason: case.approval_reason,
        allow_preparer: false,
    }
}

/// Total return value rounded per line at the purchase order's currency scale.
pub(crate) fn return_total(goods: &GoodsReturn, minor_units: u32) -> Decimal {
    goods
        .lines
        .iter()
        .map(|line| money::line_total(line.quantity, line.unit_price, minor_units))
        .fold(Decimal::ZERO, Decimal::saturating_add)
}

/// Active approval policy ID for `company_id`, or `0` when no rule is
/// published. Broken settings pointers and authorization errors fail closed.
pub(crate) async fn policy_on(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> Result<i64> {
    Ok(crate::request_approval::engine()?
        .optional_approval_submission_policy_on(sql, scope, CASE, company_id)
        .await?
        .map_or(0, |(id, _)| id))
}

pub(crate) struct SubmitReview {
    pub(crate) expected: String,
    pub(crate) requires_approval: bool,
    pub(crate) total: String,
    pub(crate) currency_code: String,
}

pub(crate) fn submit_expected(goods: &GoodsReturn, order: &Order, policy_id: i64) -> String {
    let lines: Vec<_> = goods
        .lines
        .iter()
        .map(|line| {
            json!([
                line.id,
                line.order_line_id,
                line.description,
                line.quantity.normalize().to_string(),
                line.unit_price.normalize().to_string(),
            ])
        })
        .collect();
    let total = return_total(goods, order.minor_units);
    let digest = Sha256::digest(
        json!([
            goods.id,
            policy_id,
            goods.version,
            goods.status.as_str(),
            goods.order_id,
            order.currency_code,
            order.minor_units,
            goods.reason,
            total.to_string(),
            lines,
        ])
        .to_string(),
    );
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) async fn review_submit(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
    goods: &GoodsReturn,
    order: &Order,
) -> Result<SubmitReview> {
    let policy_id = policy_on(sql, scope, company_id).await?;
    let total = return_total(goods, order.minor_units);
    Ok(SubmitReview {
        expected: submit_expected(goods, order, policy_id),
        requires_approval: policy_id != 0,
        total: total.to_string(),
        currency_code: order.currency_code.clone(),
    })
}

pub(crate) async fn submit_round(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    return_id: i64,
    version: i64,
    prior: Option<i64>,
) -> Result<i64> {
    let key = format!("purchase-return:{return_id}:v{version}");
    crate::request_approval::engine()?
        .submit_approval_in(tx, scope, CASE, return_id, &key, prior)
        .await
}

pub(crate) async fn link_workflow(
    tx: &mut MutationTransaction<'_>,
    company_id: i64,
    current: &GoodsReturn,
    request_id: i64,
) -> Result<()> {
    let old = returns::to_json(current);
    let return_id = current.id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let cols = returns::COLUMNS;
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns \
                         SET approval_request_id=$3,approval_pending=true,updated_at=now() \
                         WHERE company_id=$1 AND id=$2 AND status='submitted' AND NOT approval_pending \
                         RETURNING {cols}"
                    ),
                    &[&company_id, &return_id, &request_id],
                )
                .await?;
            let updated = returns::from_row(&row)?;
            Ok((
                (),
                vec![Change {
                    kind: "supply_chain.purchasing.return".into(),
                    id: return_id,
                    old,
                    new: returns::to_json(&updated),
                }],
            ))
        })
    })
    .await
}

struct ReturnSubject;

static RETURN_SUBJECT: ReturnSubject = ReturnSubject;

inventory::submit! {
    Contribution::new(
        CONTRIBUTIONS,
        "supply_chain/purchasing.return.subject",
        provenance!(),
        &WorkflowContribution::Subject {
            key: SUBJECT,
            aliases: &[],
            adapter: &RETURN_SUBJECT,
        },
    )
}

async fn load_subject(sql: &Transaction<'_>, tenant: i64, id: i64, mode: Load) -> Result<Subject> {
    let lock = if matches!(mode, Load::Lock) {
        " FOR UPDATE"
    } else {
        ""
    };
    let row = sql
        .query_opt(
            &format!(
                "SELECT company_id,return_number,status,version,approval_pending \
                 FROM supply_chain_purchasing_returns \
                 WHERE tenant_id=$1 AND id=$2 AND company_id > 0{lock}"
            ),
            &[&tenant, &id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Subject {
        id,
        tenant,
        status: row.try_get(2)?,
        version: row.try_get(3)?,
        facts: json!({
            "company_id": row.try_get::<_, i64>(0)?,
            "return_number": row.try_get::<_, i64>(1)?,
            "pending": row.try_get::<_, bool>(4)?,
        }),
    })
}

fn subject_company(subject: &Subject) -> Result<i64> {
    subject
        .facts
        .get("company_id")
        .and_then(Value::as_i64)
        .ok_or(Error::Invalid)
}

impl SubjectAdapter for ReturnSubject {
    fn maintenance_load<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a bilibi_authz::SystemScope,
        id: i64,
    ) -> OwnerFuture<'a, Subject> {
        Box::pin(load_subject(sql, scope.tenant(), id, Load::Lock))
    }

    fn load<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        id: i64,
        mode: Load,
    ) -> OwnerFuture<'a, Subject> {
        Box::pin(async move {
            // Workflow locks the subject before apply_in. Take the same company
            // lock as submit and cancel first, using the immutable owner.
            if matches!(mode, Load::Lock) {
                let company = returns::company_of(sql, scope.tenant(), id)
                    .await?
                    .ok_or(Error::NotFound)?;
                crate::authorize(sql, scope, company, VIEW).await?;
                if !crate::agent_operations::guard::lock_company(sql, scope, company).await? {
                    return Err(Error::Conflict);
                }
            }
            load_subject(sql, scope.tenant(), id, mode).await
        })
    }

    fn authorize<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        operation: Operation,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            if scope.principal().is_some() {
                return Err(Error::Forbidden);
            }
            let company_id = subject_company(subject)?;
            match operation {
                Operation::Read
                | Operation::ExecuteAction
                | Operation::StartRun
                | Operation::ReadRun
                | Operation::ReconcileRun
                | Operation::CompleteWork => {
                    bilibi_company::authorize_work_target(tx, scope, company_id, VIEW).await?;
                    Ok(())
                }
                _ => Err(Error::Forbidden),
            }
        })
    }

    fn persist<'a>(
        &'a self,
        _tx: &'a Transaction<'_>,
        _scope: &'a Scope,
        _subject: &'a Subject,
        _to: &'a str,
        _request: &'a Move,
    ) -> OwnerFuture<'a, Vec<Change>> {
        Box::pin(async { Err(Error::Forbidden) })
    }
}

pub(crate) fn bind(
    engine: Arc<Engine>,
    events: Arc<Events>,
    authentication: Arc<Authentication>,
) -> bilibi_module_registry::Result<()> {
    engine.bind_approval_case(
        MODULE,
        CASE,
        Arc::new(ReturnReviews {
            events,
            authentication,
        }),
    )?;
    contracts::bind(engine)
}

struct ReturnReviews {
    events: Arc<Events>,
    authentication: Arc<Authentication>,
}

fn capability(access: ApprovalAccess) -> Result<&'static str> {
    match access {
        ApprovalAccess::Read => Ok(VIEW),
        ApprovalAccess::Submit | ApprovalAccess::Recall => Ok(MANAGE_ORDERS),
        ApprovalAccess::Decide => Ok(APPROVE_ORDERS),
        ApprovalAccess::Policy => Ok(PURCHASE_RETURN_CASE.policy_capability),
        ApprovalAccess::Review => Ok(CONFIGURE),
        ApprovalAccess::Delegate => Err(Error::Forbidden),
    }
}

async fn preparer_accounts(
    sql: &Transaction<'_>,
    tenant: i64,
    goods: &GoodsReturn,
) -> Result<ApprovalIdentities> {
    let mut preparers = ApprovalIdentities::default();
    preparers.accounts.extend(
        [
            Some(goods.created_by_user_id),
            goods.created_by_impersonator_id,
            goods.submitted_by_user_id,
        ]
        .into_iter()
        .flatten(),
    );
    let rows = sql
        .query(
            "SELECT actor_user_id,actor_impersonator_id \
             FROM supply_chain_purchasing_return_events \
             WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3 \
               AND to_status IN ('draft','submitted')",
            &[&tenant, &goods.company_id, &goods.id],
        )
        .await?;
    for row in rows {
        preparers.accounts.insert(row.try_get(0)?);
        if let Some(impersonator) = row.try_get::<_, Option<i64>>(1)? {
            preparers.accounts.insert(impersonator);
        }
    }
    Ok(preparers)
}

fn build_subject(
    company_id: i64,
    goods: &GoodsReturn,
    order: &Order,
    preparers: ApprovalIdentities,
) -> ApprovalSubject {
    let supplier_name = order
        .supplier
        .as_ref()
        .map_or("Supplier", |s| s.name.as_str());
    let total = return_total(goods, order.minor_units);
    let formatted_total = format!(
        "{} {}",
        bilibi_locale::money(total, order.minor_units),
        order.currency_code,
    );
    let mut summary = vec![
        ApprovalSummary {
            label: "Return".into(),
            value: format!("Purchase return #{}", goods.return_number),
        },
        ApprovalSummary {
            label: "Order".into(),
            value: format!("Purchase order #{}", goods.order_number),
        },
        ApprovalSummary {
            label: "Supplier".into(),
            value: supplier_name.to_owned(),
        },
        ApprovalSummary {
            label: "Amount".into(),
            value: formatted_total,
        },
    ];
    if let Some(reason) = &goods.reason {
        summary.push(ApprovalSummary {
            label: "Reason".into(),
            value: reason.clone(),
        });
    }
    ApprovalSubject {
        company: company_id,
        revision: format!("v{}", goods.version),
        facts: BTreeMap::new(),
        preparers,
        beneficiaries: ApprovalIdentities::default(),
        label: format!(
            "Purchase return #{}: Purchase order #{}",
            goods.return_number, goods.order_number
        ),
        url: format!("/supply-chain/purchase-returns/{}", goods.id),
        summary,
    }
}

impl ReturnReviews {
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
        for key in [VIEW, APPROVE_ORDERS] {
            match bilibi_company::authorize_work_target(sql, &other, company, key).await {
                Ok(_) => {}
                Err(Error::Forbidden | Error::NotFound) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
}

impl ApprovalAdapter for ReturnReviews {
    fn optional_approval(&self, case: &str) -> bool {
        case == CASE
    }

    fn authorize_company<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        company: i64,
        access: ApprovalAccess,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            bilibi_company::authorize_work_target(sql, scope, company, capability(access)?).await?;
            Ok(())
        })
    }

    fn inspect<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        access: ApprovalAccess,
    ) -> OwnerFuture<'a, ApprovalSubject> {
        Box::pin(async move {
            let company_id = subject_company(subject)?;
            self.authorize_company(sql, scope, company_id, access)
                .await?;
            let goods = returns::load(sql, scope.tenant(), company_id, subject.id, false)
                .await?
                .ok_or(Error::NotFound)?;
            match access {
                ApprovalAccess::Submit
                    if goods.status != ReturnStatus::Submitted || goods.approval_pending =>
                {
                    return Err(Error::Conflict);
                }
                ApprovalAccess::Decide | ApprovalAccess::Recall
                    if goods.status != ReturnStatus::Submitted || !goods.approval_pending =>
                {
                    return Err(Error::Conflict);
                }
                _ => {}
            }
            let order = orders::get(sql, scope, company_id, goods.order_id)
                .await?
                .ok_or(Error::NotFound)?;
            let preparers = preparer_accounts(sql, subject.tenant, &goods).await?;
            let mut review = build_subject(company_id, &goods, &order, preparers);
            // Live availability belongs in the summary, never the frozen facts:
            // a shortage must still allow rejection and recall.
            if goods.approval_pending && matches!(access, ApprovalAccess::Read) {
                if let Err(why) =
                    returns::check_returnable_order(sql, scope, &goods, &order).await?
                {
                    review.summary.push(ApprovalSummary {
                        label: "Cannot post".into(),
                        value: why.text(),
                    });
                }
            }
            Ok(review)
        })
    }

    fn cover_candidate<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        company: i64,
        account: i64,
        _identity: &'a AccountIdentity,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(self.reaches(sql, scope, company, account))
    }

    fn candidate<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        company: i64,
        account: i64,
        _identity: &'a AccountIdentity,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(async move {
            if company != subject_company(subject)? {
                return Ok(false);
            }
            self.reaches(sql, scope, company, account).await
        })
    }

    fn maintenance<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a bilibi_authz::SystemScope,
        subject: &'a Subject,
    ) -> OwnerFuture<'a, ApprovalSubject> {
        Box::pin(async move {
            let company_id = subject_company(subject)?;
            let goods = returns::load(sql, scope.tenant(), company_id, subject.id, true)
                .await?
                .ok_or(Error::NotFound)?;
            let system_scope = self.authentication.for_system(sql, scope).await?;
            let order = orders::get(sql, &system_scope, company_id, goods.order_id)
                .await?
                .ok_or(Error::NotFound)?;
            let preparers = preparer_accounts(sql, subject.tenant, &goods).await?;
            Ok(build_subject(company_id, &goods, &order, preparers))
        })
    }

    fn relationship<'a>(
        &'a self,
        _sql: &'a Transaction<'_>,
        _scope: &'a Scope,
        _subject: &'a Subject,
        _key: &'a str,
        _account: i64,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(async { Err(Error::Invalid) })
    }

    fn authorize_control<'a>(
        &'a self,
        _sql: &'a Transaction<'_>,
        _scope: &'a Scope,
        _subject: &'a Subject,
        _kind: &'a str,
        _control_reference: &'a str,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async { Err(Error::Forbidden) })
    }

    fn validate_saved<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        _scope: &'a Scope,
        subject: &'a Subject,
        identities: &'a ApprovalIdentities,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            let company_id = subject_company(subject)?;
            let goods = returns::load(sql, subject.tenant, company_id, subject.id, true)
                .await?
                .ok_or(Error::NotFound)?;
            if goods.status != ReturnStatus::Submitted || !goods.approval_pending {
                return Err(Error::Conflict);
            }
            if preparer_accounts(sql, subject.tenant, &goods)
                .await?
                .overlaps(identities)
            {
                return Err(Error::Forbidden);
            }
            Ok(())
        })
    }

    fn apply_in<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        outcome: ApprovalOutcome,
        reason: &'a str,
        _input: &'a Value,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            let company_id = subject_company(subject)?;
            let cap = if outcome == ApprovalOutcome::Recalled {
                MANAGE_ORDERS
            } else {
                APPROVE_ORDERS
            };
            if !crate::agent_operations::guard::open(tx, scope, company_id, cap).await? {
                return Err(Error::Conflict);
            }
            returns::apply_workflow_outcome(
                &self.events,
                tx,
                scope,
                company_id,
                subject.id,
                outcome,
                reason,
            )
            .await
        })
    }
}
