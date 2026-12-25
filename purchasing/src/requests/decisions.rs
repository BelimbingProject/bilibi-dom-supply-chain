//! What moves a submitted request on: its approval, rejection or cancellation,
//! and the outcome of a Workflow approval round.
use super::{load_request, locked, require_status, transition};
use crate::approvals::{self, Document};
use crate::validate::{optional_text, reason};
use crate::{Outcome, Refusal, Request, RequestStatus};
use bilibi_database::{MutationTransaction, Result};
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalOutcome;
use tokio_postgres::GenericClient;

/// Applies the terminal outcome of a `base/workflow` approval round inside
/// Workflow's own mutation transaction.
pub(crate) async fn apply_workflow_outcome(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request: Request,
    outcome: ApprovalOutcome,
    reason_text: &str,
) -> Result<()> {
    let happened = match outcome {
        ApprovalOutcome::Approved => None,
        ApprovalOutcome::Rejected => Some("was rejected"),
        ApprovalOutcome::Recalled => Some("was returned to draft"),
    };
    if let Some(happened) = happened {
        let document = Document::request(&request);
        approvals::refused(tx, scope, &document, happened, reason_text).await?;
    }
    let (to, note) = match outcome {
        ApprovalOutcome::Approved => (
            RequestStatus::Approved,
            optional_text("reason", reason_text, 500).unwrap_or(None),
        ),
        ApprovalOutcome::Rejected => (
            RequestStatus::Rejected,
            optional_text("reason", reason_text, 500)
                .unwrap_or(None)
                .or_else(|| Some("Rejected in workflow approval.".into())),
        ),
        ApprovalOutcome::Recalled => (
            RequestStatus::Draft,
            optional_text("reason", reason_text, 500)
                .unwrap_or(None)
                .or_else(|| Some("Recalled from approval.".into())),
        ),
    };
    let _ = transition(tx, scope, company_id, request, to, note).await?;
    Ok(())
}

pub(crate) fn check_decide(
    scope: &Scope,
    request: &Request,
    to: RequestStatus,
    reason_text: &str,
) -> std::result::Result<Option<String>, Refusal> {
    require_status(request, &[RequestStatus::Submitted], to.as_str())?;
    if request.approval_request_id.is_some() {
        return Err(Refusal::ManagedByWorkflow);
    }
    if request.submitted_by_user_id == Some(scope.user()) {
        return Err(Refusal::OwnRequest);
    }
    reason(reason_text, to == RequestStatus::Rejected)
        .map_err(|error| Refusal::Invalid(vec![error]))
}

/// Approves or rejects a submitted request: someone other than its
/// submitter decides, and a rejection needs a reason.
pub(crate) async fn decide(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    to: RequestStatus,
    reason_text: &str,
) -> Result<Outcome<Request>> {
    let request = match locked(tx, scope, company_id, request_id).await? {
        Ok(request) => request,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let reason = match check_decide(scope, &request, to, reason_text) {
        Ok(reason) => reason,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let document = Document::request(&request);
    approvals::decided(tx, scope, &document).await?;
    if to == RequestStatus::Rejected {
        let why = reason.as_deref().unwrap_or_default();
        approvals::refused(tx, scope, &document, "was rejected", why).await?;
    }
    transition(tx, scope, company_id, request, to, reason).await
}

pub(crate) async fn prepare_cancel(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    reason_text: &str,
    lock: bool,
) -> Result<std::result::Result<(Request, Option<String>), Refusal>> {
    let request = match load_request(client, scope, company_id, request_id, lock).await? {
        Ok(request) => request,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let open = [
        RequestStatus::Draft,
        RequestStatus::Submitted,
        RequestStatus::Approved,
    ];
    if let Err(refusal) = require_status(&request, &open, "cancelled") {
        return Ok(Err(refusal));
    }
    if request.status == RequestStatus::Submitted && request.approval_request_id.is_some() {
        return Ok(Err(Refusal::ManagedByWorkflow));
    }
    let reason = match reason(reason_text, true) {
        Ok(reason) => reason,
        Err(error) => return Ok(Err(Refusal::Invalid(vec![error]))),
    };
    Ok(Ok((request, reason)))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    reason_text: &str,
) -> Result<Outcome<Request>> {
    let (request, reason) =
        match prepare_cancel(tx.sql(), scope, company_id, request_id, reason_text, true).await? {
            Ok(pair) => pair,
            Err(refusal) => return Ok(Outcome::Refused(refusal)),
        };
    if request.status == RequestStatus::Submitted {
        let document = Document::request(&request);
        approvals::decided(tx, scope, &document).await?;
        let why = reason.as_deref().unwrap_or_default();
        approvals::refused(tx, scope, &document, "was cancelled", why).await?;
    }
    transition(
        tx,
        scope,
        company_id,
        request,
        RequestStatus::Cancelled,
        reason,
    )
    .await
}
