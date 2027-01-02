//! Helpers shared by the purchase-order, purchase-request and purchase-return
//! Workflow adapters.
use crate::{APPROVE_ORDERS, VIEW};
use bilibi_database::{Error, Result};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_workflow::{
    ApprovalCase, ApprovalMode, ApprovalPolicy, ApprovalSeat, ApprovalSelector, ApprovalStage,
    Operation, Subject,
};
use serde_json::Value;
use tokio_postgres::Transaction;

/// The capabilities a candidate approver of an order or return needs.
pub(crate) const ORDER_APPROVER: &[&str] = &[VIEW, APPROVE_ORDERS];

/// The default single-stage policy of an approval case.
pub(crate) fn default_policy(case: &ApprovalCase) -> ApprovalPolicy {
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

/// The company saved in a subject's facts.
pub(crate) fn subject_company(subject: &Subject) -> Result<i64> {
    subject
        .facts
        .get("company_id")
        .and_then(Value::as_i64)
        .ok_or(Error::Invalid)
}

/// Whether `account` can reach `company` holding every capability in `capabilities`.
pub(crate) async fn reachable(
    sql: &Transaction<'_>,
    authentication: &Authentication,
    scope: &Scope,
    company: i64,
    account: i64,
    capabilities: &[&str],
) -> Result<bool> {
    let other = match authentication
        .authenticate(sql, scope.tenant(), account, String::new())
        .await
    {
        Ok(other) => other,
        Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => return Ok(false),
        Err(error) => return Err(error),
    };
    for key in capabilities {
        match bilibi_company::authorize_work_target(sql, &other, company, key).await {
            Ok(_) => {}
            Err(Error::Forbidden | Error::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Whether `account` is a candidate for `subject` in `company`, holding every
/// capability in `capabilities`.
pub(crate) async fn candidate_reachable(
    sql: &Transaction<'_>,
    authentication: &Authentication,
    scope: &Scope,
    subject: &Subject,
    company: i64,
    account: i64,
    capabilities: &[&str],
) -> Result<bool> {
    if company != subject_company(subject)? {
        return Ok(false);
    }
    reachable(sql, authentication, scope, company, account, capabilities).await
}

/// Authorizes a read operation on `subject` in `company` and returns that company.
pub(crate) async fn authorize_subject(
    tx: &Transaction<'_>,
    scope: &Scope,
    subject: &Subject,
    operation: Operation,
    capability: &str,
) -> Result<i64> {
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
            bilibi_company::authorize_work_target(tx, scope, company_id, capability).await?;
            Ok(company_id)
        }
        _ => Err(Error::Forbidden),
    }
}
