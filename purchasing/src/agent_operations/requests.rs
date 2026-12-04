//! Reviewed purchase-request operations. Pages and AI Connect commit through
//! these handlers on the plan's transaction; request history stays inside
//! the private request writes.
use super::support::{company_write, id, review, review_record};
use crate::agent_handler;
use crate::requests::{self};
use crate::{
    NewRequest, NewRequestLine, Request, RequestLine, RequestStatus, APPROVE_REQUESTS,
    MANAGE_REQUESTS,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const CREATE: &str = "supply_chain.purchasing.request.create";
pub(crate) const SUBMIT: &str = "supply_chain.purchasing.request.submit";
pub(crate) const APPROVE: &str = "supply_chain.purchasing.request.approve";
pub(crate) const REJECT: &str = "supply_chain.purchasing.request.reject";
pub(crate) const CANCEL: &str = "supply_chain.purchasing.request.cancel";

fn request_record(request: Request) -> Value {
    json!({
        "id": request.id,
        "request_number": request.request_number,
        "status": request.status.as_str(),
        "title": request.title,
        "justification": request.justification,
        "needed_on": request.needed_on,
        "lines": request.lines.iter().map(line_record).collect::<Vec<_>>(),
    })
}

fn line_record(line: &RequestLine) -> Value {
    json!({
        "id": line.id, "line_number": line.line_number, "description": line.description,
        "external_item_ref": line.external_item_ref, "quantity": line.quantity.to_string(),
        "unit": line.unit,
    })
}

fn lines(input: &Value) -> Vec<NewRequestLine> {
    input["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| NewRequestLine {
            description: bilibi_agent_api::text_field(line, "description"),
            external_item_ref: bilibi_agent_api::text_field(line, "external_item_ref"),
            quantity: bilibi_agent_api::text_field(line, "quantity"),
            unit: bilibi_agent_api::text_field(line, "unit"),
        })
        .collect()
}

fn new_request(input: &Value) -> NewRequest {
    NewRequest {
        title: bilibi_agent_api::text_field(input, "title"),
        justification: bilibi_agent_api::text_field(input, "justification"),
        needed_on: bilibi_agent_api::text_field(input, "needed_on"),
        lines: lines(input),
    }
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Save purchase request",
    )
    .await?;
    reviewed["title"] = json!(bilibi_agent_api::text_field(input, "title"));
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request = new_request(input);
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_REQUESTS,
        requests::create(tx, scope, company_id, &request),
        request_record
    )
}

async fn preview_submit(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Submit purchase request",
        "request_id",
    )
    .await
}

async fn commit_submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_REQUESTS,
        requests::submit(tx, scope, company_id, request_id),
        request_record
    )
}

async fn preview_approve(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        APPROVE_REQUESTS,
        "Approve purchase request",
        "request_id",
    )
    .await
}

async fn commit_approve(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    decide(tx, scope, input, RequestStatus::Approved).await
}

async fn preview_reject(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        APPROVE_REQUESTS,
        "Reject purchase request",
        "request_id",
    )
    .await
}

async fn commit_reject(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    decide(tx, scope, input, RequestStatus::Rejected).await
}

async fn decide(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
    to: RequestStatus,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        APPROVE_REQUESTS,
        requests::decide(tx, scope, company_id, request_id, to, &reason),
        request_record
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Cancel purchase request",
        "request_id",
    )
    .await
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_REQUESTS,
        requests::cancel(tx, scope, company_id, request_id, &reason),
        request_record
    )
}

agent_handler!(RequestCreate, preview_create, commit_create);
agent_handler!(RequestSubmit, preview_submit, commit_submit);
agent_handler!(RequestApprove, preview_approve, commit_approve);
agent_handler!(RequestReject, preview_reject, commit_reject);
agent_handler!(RequestCancel, preview_cancel, commit_cancel);
pub(crate) static REQUEST_CREATE: RequestCreate = RequestCreate;
pub(crate) static REQUEST_SUBMIT: RequestSubmit = RequestSubmit;
pub(crate) static REQUEST_APPROVE: RequestApprove = RequestApprove;
pub(crate) static REQUEST_REJECT: RequestReject = RequestReject;
pub(crate) static REQUEST_CANCEL: RequestCancel = RequestCancel;

fn text_prop() -> Value {
    json!({"type":"string"})
}

fn line_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "description": text_prop(), "external_item_ref": text_prop(),
        "quantity": text_prop(), "unit": text_prop()
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","title"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "title": text_prop(), "justification": text_prop(), "needed_on": text_prop(),
        "lines":{"type":"array","items": line_schema()}
    }})
}

pub(crate) fn id_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn reason_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "reason": text_prop()
    }})
}
