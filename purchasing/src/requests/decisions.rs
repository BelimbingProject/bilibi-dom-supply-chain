//! What moves a purchase request after confirmation or Workflow submission:
//! cancellation and the outcome of a Workflow approval round.
use super::{load_request, require_status, transition, Stamps};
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
    let (to, stamps, note) = match outcome {
        ApprovalOutcome::Approved => (
            RequestStatus::Approved,
            Stamps::Decided,
            optional_text("reason", reason_text, 500).unwrap_or(None),
        ),
        ApprovalOutcome::Rejected => (
            RequestStatus::Rejected,
            Stamps::Decided,
            optional_text("reason", reason_text, 500)
                .unwrap_or(None)
                .or_else(|| Some("Rejected in workflow approval.".into())),
        ),
        ApprovalOutcome::Recalled => (
            RequestStatus::Draft,
            Stamps::ReturnedToDraft,
            optional_text("reason", reason_text, 500)
                .unwrap_or(None)
                .or_else(|| Some("Recalled from approval.".into())),
        ),
    };
    let _ = transition(tx, scope, company_id, request, to, stamps, note).await?;
    Ok(())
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
        let why = reason.as_deref().unwrap_or_default();
        approvals::refused(tx, scope, &document, "was cancelled", why).await?;
    }
    transition(
        tx,
        scope,
        company_id,
        request,
        RequestStatus::Cancelled,
        Stamps::Cancelled,
        reason,
    )
    .await
}
