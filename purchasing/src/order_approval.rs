//! Optional purchase-order approval on Platform `base/workflow` (ADR 15).
//!
//! With no published rule for the company, an authorized buyer confirms an
//! order or changed-line amendment in one step, recorded under their account.
//! When a rule is published on `/workflow/approval-rules`, submission opens a
//! Workflow round and final approval, rejection or recall commits inside
//! Workflow's own mutation transaction.
use crate::{
    money, order_events, order_lifecycle, orders, Order, OrderStatus, APPROVE_ORDERS, CONFIGURE,
    MANAGE_ORDERS, MODULE, VIEW,
};
use bilibi_authz::SystemAuthentication;
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_events::Events;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_notifications::TodoAmount;
use bilibi_principal_directory::{PrincipalDirectory, PrincipalKind, PrincipalRef, Query};
use bilibi_tenancy::{AccountIdentity, Authentication, Scope};
use bilibi_workflow::{
    ApprovalAccess, ApprovalAdapter, ApprovalCase, ApprovalDecisionAction, ApprovalFact,
    ApprovalFactKind, ApprovalIdentities, ApprovalMode, ApprovalOutcome, ApprovalPolicy,
    ApprovalSeat, ApprovalSelector, ApprovalStage, ApprovalSubject, ApprovalSummary,
    Contribution as WorkflowContribution, Engine, Load, Operation, OwnerFuture, Request as Move,
    Subject, SubjectAdapter, CONTRIBUTIONS,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use tokio_postgres::Transaction;

/// Workflow subject key and approval case key for purchase orders.
pub const SUBJECT: &str = "supply_chain.purchase_order";
pub const CASE: &str = "supply_chain.purchase_order";
pub const DECIDE: &str = "supply_chain.purchase_order.decide";
pub const DECIDE_CONTRACT: &str = "supply_chain.purchasing.order.approval.decide";
pub const POLICY_CONTRACT: &str = "supply_chain.purchasing.order.approval.rules";
pub const RECALL_CONTRACT: &str = "supply_chain.purchasing.order.approval.recall";
pub const DELEGATION_CONTRACT: &str = "supply_chain.purchasing.order.approval.delegate";
pub const REVOKE_CONTRACT: &str = "supply_chain.purchasing.order.approval.revoke";
pub const REVIEW_CONTRACT: &str = "supply_chain.purchasing.order.approval.review";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

pub(crate) const PURCHASE_ORDER_CASE: ApprovalCase = ApprovalCase {
    key: CASE,
    label: "Purchase order",
    subject: SUBJECT,
    process: CASE,
    decisions: &[ApprovalDecisionAction {
        label: "Purchase order approval",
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
    facts: &[("amount", ApprovalFactKind::Money)],
    relationships: &[],
    required_capabilities: &[APPROVE_ORDERS],
    distinct_stages: true,
    approval_reason: false,
    reason_characters: 500,
    reason_bytes: 2000,
    allow_preparer: false,
    delegation: true,
    forbid_impersonation: false,
    step_up: None,
};

bilibi_workflow::declare_approval_case!(
    contracts,
    "supply_chain/purchasing",
    PURCHASE_ORDER_CASE,
    policy: "supply_chain.purchasing.order.approval.rules",
    recall: "supply_chain.purchasing.order.approval.recall",
    delegation: "supply_chain.purchasing.order.approval.delegate",
    revoke: "supply_chain.purchasing.order.approval.revoke",
    review: "supply_chain.purchasing.order.approval.review",
    step_up: &[],
    decision_input: || json!({"type": "object", "properties": {}}),
    decisions: [(
        DECISION,
        "supply_chain.purchasing.order.approval.decide",
        "supply_chain.purchase_order.decide",
        "supply-chain.purchasing.orders.approve"
    )]
);

/// Returns the default single-stage policy for purchase orders. Workflow
/// publishes it only when a user explicitly saves the rules.
pub fn default_order_approval_rules() -> ApprovalPolicy {
    default_policy(&PURCHASE_ORDER_CASE)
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
                delegation: case.delegation,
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

/// Returns the published policy ID for `company_id`, or `0` when no rule is
/// published. Lookup, authorization and validation errors propagate unchanged.
pub(crate) async fn policy_on(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> Result<i64> {
    crate::approvals::submission_policy(sql, scope, company_id, CASE).await
}

pub(crate) use crate::approvals::Submission;

pub(crate) async fn submission(
    sql: &Transaction<'_>,
    scope: &Scope,
    order: &Order,
) -> Result<Submission> {
    let route = crate::approvals::submission(sql, scope, order.company_id, CASE).await?;
    if route == Submission::Ask && order.status != OrderStatus::Draft {
        return Err(Error::Forbidden);
    }
    Ok(route)
}

pub(crate) struct SubmitReview {
    pub(crate) ask: bool,
    pub(crate) expected: String,
    pub(crate) requires_approval: bool,
    pub(crate) total: String,
    pub(crate) currency_code: String,
}

pub(crate) fn submit_expected(order: &Order, route: Submission) -> String {
    let policy_id = match route {
        Submission::Workflow(id) => Some(id),
        Submission::Direct => Some(0),
        Submission::Ask => None,
    };
    let lines: Vec<_> = order
        .lines
        .iter()
        .map(|line| {
            json!([
                line.id,
                line.description,
                line.external_item_ref,
                line.requested_on,
                line.confirmed_on,
                line.quantity.normalize().to_string(),
                line.unit,
                line.unit_price.normalize().to_string(),
                line.unit_weight.map(|w| w.normalize().to_string()),
                line.tax_code_id,
                line.tax_rate.map(|r| r.normalize().to_string()),
            ])
        })
        .collect();
    let charges: Vec<_> = order
        .charges
        .iter()
        .map(|charge| {
            json!([
                charge.id,
                charge.description,
                charge.charge_type,
                charge.supplier_id,
                charge.currency_code,
                charge.amount.normalize().to_string(),
                charge.allocation_method.as_str(),
            ])
        })
        .collect();
    let digest = Sha256::digest(
        json!([
            order.id,
            policy_id,
            order.confirmation_requested,
            order.version,
            order.status.as_str(),
            order.amendment_count,
            order.supplier_id,
            order.currency_code,
            order.reference,
            order.deliver_to,
            order.notes,
            order.expected_on,
            order.total.to_string(),
            lines,
            charges,
        ])
        .to_string(),
    );
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn amend_revision(lines: &[orders::ValidLine], policy_id: Option<i64>) -> String {
    let base = orders::pricing_revision(lines);
    match policy_id {
        None => base,
        Some(policy) => {
            let digest = Sha256::digest(json!([base, policy]).to_string());
            digest.iter().map(|byte| format!("{byte:02x}")).collect()
        }
    }
}

pub(crate) async fn review_submit(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
    order: &Order,
) -> Result<SubmitReview> {
    debug_assert_eq!(order.company_id, company_id);
    let route = submission(sql, scope, order).await?;
    Ok(SubmitReview {
        ask: route == Submission::Ask,
        expected: submit_expected(order, route),
        requires_approval: route != Submission::Direct,
        total: order.total.to_string(),
        currency_code: order.currency_code.clone(),
    })
}

pub(crate) async fn submit_round(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    order_id: i64,
    version: i64,
    prior: Option<i64>,
) -> Result<i64> {
    let key = format!("purchase-order:{order_id}:v{version}");
    crate::request_approval::engine()?
        .submit_approval_in(tx, scope, CASE, order_id, &key, prior)
        .await
}

pub(crate) async fn link_workflow(
    tx: &mut MutationTransaction<'_>,
    company_id: i64,
    current: &Order,
    request_id: i64,
) -> Result<()> {
    let old = orders::to_json(current);
    let order_id = current.id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let cols = orders::COLUMNS;
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_orders \
                         SET approval_request_id=$3,approval_pending=true,updated_at=now() AT TIME ZONE 'UTC' \
                         WHERE company_id=$1 AND id=$2 AND status='submitted' AND NOT approval_pending \
                         RETURNING {cols}"
                    ),
                    &[&company_id, &order_id, &request_id],
                )
                .await?;
            let updated = orders::from_row(&row)?;
            Ok((
                (),
                vec![Change {
                    kind: "supply_chain.purchasing.order".into(),
                    id: order_id,
                    old,
                    new: orders::to_json(&updated),
                }],
            ))
        })
    })
    .await
}

async fn unscoped_order(
    sql: &Transaction<'_>,
    tenant: i64,
    company_id: i64,
    order_id: i64,
) -> Result<Option<Order>> {
    let Some(mut order) = orders::header(sql, tenant, company_id, "id", order_id, true).await?
    else {
        return Ok(None);
    };
    order.lines = orders::current_lines(sql, tenant, &[order.id])
        .await?
        .remove(&order.id)
        .unwrap_or_default();
    order.supplier = crate::suppliers::get(sql, tenant, company_id, order.supplier_id).await?;
    Ok(Some(order))
}

struct OrderSubject;

static ORDER_SUBJECT: OrderSubject = OrderSubject;

inventory::submit! {
    Contribution::new(
        CONTRIBUTIONS,
        "supply_chain/purchasing.order.subject",
        provenance!(),
        &WorkflowContribution::Subject {
            key: SUBJECT,
            aliases: &[],
            adapter: &ORDER_SUBJECT,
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
                "SELECT company_id,order_number,status,version,approval_pending \
                 FROM supply_chain_purchasing_orders \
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
            "order_number": row.try_get::<_, i64>(1)?,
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

impl SubjectAdapter for OrderSubject {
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
        Box::pin(load_subject(sql, scope.tenant(), id, mode))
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
    directory: Arc<PrincipalDirectory>,
) -> bilibi_module_registry::Result<()> {
    engine.bind_approval_case(
        MODULE,
        CASE,
        Arc::new(OrderReviews {
            events,
            authentication,
            directory,
        }),
    )?;
    contracts::bind(engine)
}

struct OrderReviews {
    events: Arc<Events>,
    authentication: Arc<Authentication>,
    directory: Arc<PrincipalDirectory>,
}

fn capability(access: ApprovalAccess) -> &'static str {
    match access {
        ApprovalAccess::Read => VIEW,
        ApprovalAccess::Submit | ApprovalAccess::Recall => MANAGE_ORDERS,
        ApprovalAccess::Decide | ApprovalAccess::Delegate => APPROVE_ORDERS,
        ApprovalAccess::Policy => PURCHASE_ORDER_CASE.policy_capability,
        ApprovalAccess::Review => CONFIGURE,
    }
}

async fn preparer_accounts(sql: &Transaction<'_>, order: &Order) -> Result<ApprovalIdentities> {
    let mut preparers = ApprovalIdentities::default();
    if order.amendment_count == 0 {
        preparers.accounts.extend(
            [
                Some(order.created_by_user_id),
                order.created_by_impersonator_id,
                order.submitted_by_user_id,
            ]
            .into_iter()
            .flatten(),
        );
    } else {
        if let Some(submitted) = order.submitted_by_user_id {
            preparers.accounts.insert(submitted);
        }
        if let Some(row) = sql
            .query_opt(
                "SELECT amended_by_user_id,amended_by_impersonator_id \
                 FROM supply_chain_purchasing_order_amendments \
                 WHERE order_id=$1 AND amendment_number=$2",
                &[&order.id, &order.amendment_count],
            )
            .await?
        {
            preparers.accounts.insert(row.try_get(0)?);
            if let Some(impersonator) = row.try_get::<_, Option<i64>>(1)? {
                preparers.accounts.insert(impersonator);
            }
        }
    }
    Ok(preparers)
}

fn build_subject(company_id: i64, order: &Order, preparers: ApprovalIdentities) -> ApprovalSubject {
    let supplier_name = order
        .supplier
        .as_ref()
        .map_or("Supplier", |s| s.name.as_str());
    let formatted_total = format!(
        "{} {}",
        bilibi_locale::money(order.total, order.minor_units),
        order.currency_code,
    );
    let mut summary = vec![
        ApprovalSummary {
            label: "Purchase order number".into(),
            value: order.order_number.to_string(),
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
    if let Some(reference) = &order.reference {
        summary.push(ApprovalSummary {
            label: "Supplier reference".into(),
            value: reference.clone(),
        });
    }
    if let Some(address) = &order.deliver_to {
        summary.push(ApprovalSummary {
            label: "Deliver to".into(),
            value: address.clone(),
        });
    }
    if let Some(expected_on) = &order.expected_on {
        summary.push(ApprovalSummary {
            label: "Expected delivery".into(),
            value: expected_on.clone(),
        });
    }
    if order.amendment_count > 0 {
        summary.push(ApprovalSummary {
            label: "Amendment".into(),
            value: format!("#{}", order.amendment_count),
        });
    }
    ApprovalSubject {
        company: company_id,
        revision: format!("v{}", order.version),
        facts: BTreeMap::from([(
            "amount".into(),
            ApprovalFact::Money {
                currency: order.currency_code.clone(),
                value: order.total.to_string(),
            },
        )]),
        preparers,
        beneficiaries: ApprovalIdentities::default(),
        label: format!("Purchase order #{}: {}", order.order_number, supplier_name),
        url: format!("/supply-chain/purchase-orders/{}", order.id),
        summary,
    }
}

impl OrderReviews {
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

impl ApprovalAdapter for OrderReviews {
    fn optional_approval(&self, case: &str) -> bool {
        case == CASE
    }

    fn todo_amount(&self, subject: &ApprovalSubject) -> Option<TodoAmount> {
        let ApprovalFact::Money { currency, value } = subject.facts.get("amount")? else {
            return None;
        };
        Some(TodoAmount {
            currency: currency.clone(),
            value: value.parse().ok()?,
        })
    }

    fn authorize_company<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        company: i64,
        access: ApprovalAccess,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            bilibi_company::authorize_work_target(sql, scope, company, capability(access)).await?;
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
            let order = orders::get(sql, scope, company_id, subject.id)
                .await?
                .ok_or(Error::NotFound)?;
            match access {
                ApprovalAccess::Submit
                    if order.status != OrderStatus::Submitted || order.approval_pending =>
                {
                    return Err(Error::Conflict);
                }
                ApprovalAccess::Decide | ApprovalAccess::Recall
                    if order.status != OrderStatus::Submitted || !order.approval_pending =>
                {
                    return Err(Error::Conflict);
                }
                _ => {}
            }
            let preparers = preparer_accounts(sql, &order).await?;
            let mut subject = build_subject(company_id, &order, preparers);
            if matches!(access, ApprovalAccess::Read) {
                if let Ok(creator) =
                    PrincipalRef::new(PrincipalKind::User, order.created_by_user_id)
                {
                    let prepared_by = self
                        .directory
                        .rank(sql, scope, &[creator], &Query::default())
                        .await
                        .map_or_else(|_| creator.durable_label(), |names| names.label(creator));
                    subject.summary.insert(
                        1,
                        ApprovalSummary {
                            label: "Prepared by".into(),
                            value: prepared_by,
                        },
                    );
                }
            }
            Ok(subject)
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
            let mut order = unscoped_order(sql, scope.tenant(), company_id, subject.id)
                .await?
                .ok_or(Error::NotFound)?;
            let scope = self.authentication.for_system(sql, scope).await?;
            money::price_orders(sql, &scope, std::slice::from_mut(&mut order)).await?;
            let preparers = preparer_accounts(sql, &order).await?;
            Ok(build_subject(company_id, &order, preparers))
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
            let order = unscoped_order(sql, subject.tenant, company_id, subject.id)
                .await?
                .ok_or(Error::NotFound)?;
            if order.status != OrderStatus::Submitted || !order.approval_pending {
                return Err(Error::Conflict);
            }
            if preparer_accounts(sql, &order).await?.overlaps(identities) {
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
            let before = order_events::before(tx, company_id, subject.id).await?;
            let applied = order_lifecycle::apply_workflow_outcome(
                tx, scope, company_id, subject.id, outcome, reason,
            )
            .await?;
            order_events::publish(&self.events, tx, company_id, before, &applied).await?;
            Ok(())
        })
    }
}
