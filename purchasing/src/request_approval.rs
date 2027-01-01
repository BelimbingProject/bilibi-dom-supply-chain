//! Optional purchase-request approval on Platform `base/workflow` (ADR 15).
//!
//! With no published purchase-request approval rule, confirming a draft
//! completes in one step (`approved`) and notifies nobody. When a company
//! publishes a rule, Workflow owns the rules (`/workflow/approval-rules`),
//! waiting list (`/workflow/approvals`), temporary cover, exceptions register
//! and independence checks; Purchasing proves the request's company, revision,
//! preparers and typed routing facts (`amount` and `category`), and applies
//! the terminal outcome (`approved`, `rejected`, or `recalled` back to `draft`)
//! inside Workflow's own mutation transaction.
use crate::{
    requests, FieldError, Refusal, Request, RequestStatus, APPROVE_REQUESTS, CONFIGURE,
    MANAGE_REQUESTS, MODULE, VIEW_REQUESTS,
};
use bilibi_authz::SystemAuthentication;
use bilibi_currency::Currencies;
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_principal_directory::PrincipalDirectory;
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
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};
use tokio_postgres::Transaction;

/// Workflow subject key and approval case key for purchase requests.
pub const SUBJECT: &str = "supply_chain.purchase_request";
pub const CASE: &str = "supply_chain.purchase_request";
pub const DECIDE: &str = "supply_chain.purchase_request.decide";
pub const DECIDE_CONTRACT: &str = "supply_chain.purchasing.request.approval.decide";
pub const POLICY_CONTRACT: &str = "supply_chain.purchasing.request.approval.rules";
pub const RECALL_CONTRACT: &str = "supply_chain.purchasing.request.approval.recall";
pub const DELEGATION_CONTRACT: &str = "supply_chain.purchasing.request.approval.delegate";
pub const REVOKE_CONTRACT: &str = "supply_chain.purchasing.request.approval.revoke";
pub const REVIEW_CONTRACT: &str = "supply_chain.purchasing.request.approval.review";

const DEFAULT_CATEGORY: &str = "general";

struct Bound {
    engine: Arc<Engine>,
    currencies: Arc<Currencies>,
}

static BOUND: OnceLock<Bound> = OnceLock::new();

pub(crate) fn engine() -> Result<&'static Arc<Engine>> {
    BOUND.get().map(|b| &b.engine).ok_or(Error::Internal)
}

pub(crate) fn currencies() -> Result<&'static Arc<Currencies>> {
    BOUND.get().map(|b| &b.currencies).ok_or(Error::Internal)
}

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

pub(crate) const PURCHASE_REQUEST_CASE: ApprovalCase = ApprovalCase {
    key: CASE,
    label: "Purchase request",
    subject: SUBJECT,
    process: CASE,
    decisions: &[ApprovalDecisionAction {
        label: "Purchase request approval",
        key: DECIDE,
        capability: APPROVE_REQUESTS,
        contract: DECIDE_CONTRACT,
    }],
    default_policy,
    recall_capability: MANAGE_REQUESTS,
    delegation_capability: APPROVE_REQUESTS,
    policy_capability: crate::MANAGE_APPROVAL_RULES,
    review_capability: CONFIGURE,
    policy_contract: POLICY_CONTRACT,
    recall_contract: RECALL_CONTRACT,
    delegation_contract: DELEGATION_CONTRACT,
    revoke_contract: REVOKE_CONTRACT,
    review_contract: REVIEW_CONTRACT,
    facts: &[
        ("amount", ApprovalFactKind::Money),
        ("category", ApprovalFactKind::Code),
    ],
    relationships: &[],
    required_capabilities: &[APPROVE_REQUESTS],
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
    PURCHASE_REQUEST_CASE,
    policy: "supply_chain.purchasing.request.approval.rules",
    recall: "supply_chain.purchasing.request.approval.recall",
    delegation: "supply_chain.purchasing.request.approval.delegate",
    revoke: "supply_chain.purchasing.request.approval.revoke",
    review: "supply_chain.purchasing.request.approval.review",
    step_up: &[],
    decision_input: || json!({"type": "object", "properties": {}}),
    decisions: [(
        DECISION,
        "supply_chain.purchasing.request.approval.decide",
        "supply_chain.purchase_request.decide",
        "supply-chain.purchasing.requests.approve"
    )]
);

/// Returns the default single-stage policy for purchase requests. Workflow
/// publishes it only when a user explicitly saves the rules.
pub fn default_request_approval_rules() -> ApprovalPolicy {
    default_policy(&PURCHASE_REQUEST_CASE)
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

struct RequestSubject;

static REQUEST_SUBJECT: RequestSubject = RequestSubject;

inventory::submit! {
    Contribution::new(
        CONTRIBUTIONS,
        "supply_chain/purchasing.request.subject",
        provenance!(),
        &WorkflowContribution::Subject {
            key: SUBJECT,
            aliases: &[],
            adapter: &REQUEST_SUBJECT,
        },
    )
}

async fn load_subject(sql: &Transaction<'_>, tenant: i64, id: i64, mode: Load) -> Result<Subject> {
    let (company_id, request) = requests::load_by_id(sql, tenant, id, matches!(mode, Load::Lock))
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Subject {
        id: request.id,
        tenant,
        status: request.status.as_str().to_owned(),
        version: request.version,
        facts: json!({
            "company_id": company_id,
            "request_number": request.request_number,
        }),
    })
}

impl SubjectAdapter for RequestSubject {
    fn maintenance_load<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a bilibi_authz::SystemScope,
        id: i64,
    ) -> OwnerFuture<'a, Subject> {
        Box::pin(load_subject(tx, scope.tenant(), id, Load::Lock))
    }

    fn load<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a Scope,
        id: i64,
        mode: Load,
    ) -> OwnerFuture<'a, Subject> {
        Box::pin(load_subject(tx, scope.tenant(), id, mode))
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
            let company_id = subject
                .facts
                .get("company_id")
                .and_then(Value::as_i64)
                .ok_or(Error::Invalid)?;
            match operation {
                Operation::Read
                | Operation::ExecuteAction
                | Operation::StartRun
                | Operation::ReadRun
                | Operation::ReconcileRun
                | Operation::CompleteWork => {
                    bilibi_company::authorize_work_target(tx, scope, company_id, VIEW_REQUESTS)
                        .await?;
                    requests::require_visible(tx, scope, company_id, subject.id).await?;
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
    currencies: Arc<Currencies>,
    authentication: Arc<Authentication>,
    directory: Arc<PrincipalDirectory>,
) -> bilibi_module_registry::Result<()> {
    let _ = BOUND.set(Bound {
        engine: engine.clone(),
        currencies: currencies.clone(),
    });
    engine.bind_approval_case(
        MODULE,
        CASE,
        Arc::new(RequestApprovalOwner {
            currencies,
            authentication,
            directory,
        }),
    )?;
    contracts::bind(engine)
}

struct RequestApprovalOwner {
    currencies: Arc<Currencies>,
    authentication: Arc<Authentication>,
    directory: Arc<PrincipalDirectory>,
}

fn capability(access: ApprovalAccess) -> &'static str {
    match access {
        ApprovalAccess::Read => VIEW_REQUESTS,
        ApprovalAccess::Submit | ApprovalAccess::Recall => MANAGE_REQUESTS,
        ApprovalAccess::Decide | ApprovalAccess::Delegate => APPROVE_REQUESTS,
        ApprovalAccess::Policy => PURCHASE_REQUEST_CASE.policy_capability,
        ApprovalAccess::Review => CONFIGURE,
    }
}

pub(crate) async fn resolve_currency(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_currency: Option<&str>,
    currencies: &Currencies,
) -> Result<Option<String>> {
    if let Some(code) = request_currency {
        return Ok(Some(code.to_owned()));
    }
    let org = OrganisationId::new(company_id).map_err(|_| Error::Invalid)?;
    Ok(currencies
        .base(sql, scope, Some(org))
        .await?
        .map(|c| c.code))
}

/// The currency an estimate without its own is in: the company's base.
pub(crate) async fn base_currency(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
) -> Result<Option<bilibi_currency::Currency>> {
    let org = OrganisationId::new(company_id).map_err(|_| Error::Invalid)?;
    currencies()?.base(client, scope, Some(org)).await
}

pub(crate) struct SubmitReview {
    pub(crate) expected: String,
    pub(crate) requires_approval: bool,
    pub(crate) currency_code: Option<String>,
    pub(crate) estimated_total: String,
}

/// Active approval policy ID for `company_id`, or `0` when none is published.
/// Broken settings pointers fail closed instead of returning `0`.
pub(crate) async fn policy_on(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> Result<i64> {
    crate::approvals::submission_policy(sql, scope, company_id, CASE).await
}

pub(crate) fn submit_expected(
    request: &Request,
    policy_id: i64,
    resolved_currency: Option<&str>,
) -> String {
    let lines: Vec<Value> = request
        .lines
        .iter()
        .map(|line| {
            json!([
                line.line_number,
                line.description,
                line.external_item_ref,
                line.quantity.normalize().to_string(),
                line.unit,
                line.estimated_unit_price
                    .map(|price| price.normalize().to_string()),
            ])
        })
        .collect();
    let digest = Sha256::digest(
        json!([
            request.id,
            policy_id,
            request.version,
            request.status.as_str(),
            request.title,
            request.justification,
            request.needed_on,
            request.currency_code,
            resolved_currency,
            request.estimated_total().normalize().to_string(),
            request.category,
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
    request: &Request,
) -> Result<std::result::Result<SubmitReview, Refusal>> {
    let policy_id = policy_on(sql, scope, company_id).await?;
    let requires_approval = policy_id != 0;
    let currency_code = if requires_approval {
        let Some(code) = resolve_currency(
            sql,
            scope,
            company_id,
            request.currency_code.as_deref(),
            currencies()?,
        )
        .await?
        else {
            return Ok(Err(Refusal::Invalid(vec![FieldError::new(
                "currency_code",
                "is required when approval rules are active",
            )])));
        };
        Some(code)
    } else {
        request.currency_code.clone()
    };
    Ok(Ok(SubmitReview {
        expected: submit_expected(request, policy_id, currency_code.as_deref()),
        requires_approval,
        currency_code,
        estimated_total: request.estimated_total().to_string(),
    }))
}

/// `kept` is the amount text the open round was saved with, when that was
/// before amounts were rounded.
fn build_subject(
    company_id: i64,
    request: &Request,
    currency: String,
    kept: Option<String>,
    lines: Vec<ApprovalSummary>,
    requested_by: Option<String>,
) -> ApprovalSubject {
    let mut preparers = ApprovalIdentities::default();
    preparers.accounts.extend(
        [
            Some(request.created_by_user_id),
            request.created_by_impersonator_id,
            request.submitted_by_user_id,
        ]
        .into_iter()
        .flatten(),
    );
    let category = request
        .category
        .clone()
        .unwrap_or_else(|| DEFAULT_CATEGORY.to_owned());
    let total = request.estimated_total();
    let mut summary = Vec::new();
    if let Some(requested_by) = requested_by {
        summary.push(ApprovalSummary {
            label: "Requested by".into(),
            value: requested_by,
        });
    }
    summary.extend(lines);
    summary.push(ApprovalSummary {
        label: "Title".into(),
        value: request.title.clone(),
    });
    summary.push(ApprovalSummary {
        label: "Amount".into(),
        value: format!(
            "{currency} {}",
            bilibi_locale::money(total, request.minor_units)
        ),
    });
    if let Some(cat) = &request.category {
        summary.push(ApprovalSummary {
            label: "Category".into(),
            value: cat.clone(),
        });
    }
    if let Some(needed) = &request.needed_on {
        summary.push(ApprovalSummary {
            label: "Needed by".into(),
            value: needed.clone(),
        });
    }
    ApprovalSubject {
        company: company_id,
        revision: format!("v{}", request.version),
        facts: BTreeMap::from([
            (
                "amount".into(),
                ApprovalFact::Money {
                    currency,
                    value: kept.unwrap_or_else(|| total.to_string()),
                },
            ),
            ("category".into(), ApprovalFact::Code { value: category }),
        ]),
        preparers,
        beneficiaries: ApprovalIdentities::default(),
        label: format!(
            "Purchase request #{}: {}",
            request.request_number, request.title
        ),
        url: format!("/supply-chain/purchase-requests/{}", request.id),
        summary,
    }
}

async fn holds_view(sql: &Transaction<'_>, scope: &Scope, company_id: i64) -> Result<bool> {
    match bilibi_company::authorize_work_target(sql, scope, company_id, crate::VIEW).await {
        Ok(_) => Ok(true),
        Err(Error::Forbidden | Error::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

impl RequestApprovalOwner {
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
        match bilibi_company::authorize_work_target(sql, &other, company, APPROVE_REQUESTS).await {
            Ok(_) => Ok(true),
            Err(Error::Forbidden | Error::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

impl ApprovalAdapter for RequestApprovalOwner {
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
            let (company_id, mut request) =
                requests::load_by_id(sql, scope.tenant(), subject.id, false)
                    .await?
                    .ok_or(Error::NotFound)?;
            self.authorize_company(sql, scope, company_id, access)
                .await?;
            if matches!(
                access,
                ApprovalAccess::Read | ApprovalAccess::Recall | ApprovalAccess::Submit
            ) {
                requests::require_visible(sql, scope, company_id, subject.id).await?;
            }
            match access {
                ApprovalAccess::Submit
                    if request.status != RequestStatus::Submitted
                        || request.approval_request_id.is_some() =>
                {
                    return Err(Error::Conflict);
                }
                ApprovalAccess::Decide | ApprovalAccess::Recall
                    if request.status != RequestStatus::Submitted
                        || request.approval_request_id.is_none() =>
                {
                    return Err(Error::Conflict);
                }
                _ => {}
            }
            let currency = resolve_currency(
                sql,
                scope,
                company_id,
                request.currency_code.as_deref(),
                &self.currencies,
            )
            .await?
            .ok_or(Error::Invalid)?;
            crate::money::price_requests(sql, scope, std::slice::from_mut(&mut request)).await?;
            let kept = crate::money::kept_amount(sql, scope.tenant(), &request).await?;
            let requested_by = crate::approvals::lines::account_label(
                &self.directory,
                sql,
                scope,
                request.created_by_user_id,
                request.created_by_impersonator_id,
            )
            .await;
            let compare = matches!(access, ApprovalAccess::Read)
                && holds_view(sql, scope, company_id).await?;
            let lines =
                crate::approvals::lines::request_lines(sql, scope, &request, &currency, compare)
                    .await?;
            Ok(build_subject(
                company_id,
                &request,
                currency,
                kept,
                lines,
                requested_by,
            ))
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
        _subject: &'a Subject,
        company: i64,
        account: i64,
        _identity: &'a AccountIdentity,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(self.reaches(sql, scope, company, account))
    }

    fn maintenance<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a bilibi_authz::SystemScope,
        subject: &'a Subject,
    ) -> OwnerFuture<'a, ApprovalSubject> {
        Box::pin(async move {
            let (company_id, mut request) =
                requests::load_by_id(sql, scope.tenant(), subject.id, false)
                    .await?
                    .ok_or(Error::NotFound)?;
            let scope = self.authentication.for_system(sql, scope).await?;
            let currency = resolve_currency(
                sql,
                &scope,
                company_id,
                request.currency_code.as_deref(),
                &self.currencies,
            )
            .await?
            .ok_or(Error::Invalid)?;
            crate::money::price_requests(sql, &scope, std::slice::from_mut(&mut request)).await?;
            let kept = crate::money::kept_amount(sql, scope.tenant(), &request).await?;
            let requested_by = crate::approvals::lines::account_label(
                &self.directory,
                sql,
                &scope,
                request.created_by_user_id,
                request.created_by_impersonator_id,
            )
            .await;
            let lines =
                crate::approvals::lines::request_lines(sql, &scope, &request, &currency, false)
                    .await?;
            Ok(build_subject(
                company_id,
                &request,
                currency,
                kept,
                lines,
                requested_by,
            ))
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
        scope: &'a Scope,
        subject: &'a Subject,
        _identities: &'a ApprovalIdentities,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            let (_company_id, request) =
                requests::load_by_id(sql, scope.tenant(), subject.id, true)
                    .await?
                    .ok_or(Error::NotFound)?;
            if request.status != RequestStatus::Submitted || request.approval_request_id.is_none() {
                return Err(Error::Conflict);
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
            let (company_id, request) =
                requests::load_by_id(tx.sql(), scope.tenant(), subject.id, true)
                    .await?
                    .ok_or(Error::NotFound)?;
            if request.status != RequestStatus::Submitted || request.approval_request_id.is_none() {
                return Err(Error::Conflict);
            }
            requests::apply_workflow_outcome(tx, scope, company_id, request, outcome, reason).await
        })
    }
}
