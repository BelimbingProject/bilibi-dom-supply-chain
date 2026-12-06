//! Reviewed purchase-request operations. Pages and AI Connect commit through
//! these handlers on the plan's transaction; request history stays inside
//! the private request writes.
use super::support::{check_revision, company_write, db, id, review, review_record, sql_refusal};
use crate::agent_handler;
use crate::requests::{self};
use crate::{
    NewRequest, NewRequestLine, Request, RequestLine, RequestStatus, APPROVE_REQUESTS,
    MANAGE_REQUESTS,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};

pub(crate) const CREATE: &str = "supply_chain.purchasing.request.create";
pub(crate) const SUBMIT: &str = "supply_chain.purchasing.request.submit";
pub(crate) const APPROVE: &str = "supply_chain.purchasing.request.approve";
pub(crate) const REJECT: &str = "supply_chain.purchasing.request.reject";
pub(crate) const CANCEL: &str = "supply_chain.purchasing.request.cancel";

pub(crate) fn revision(request: &Request) -> String {
    super::support::revision(
        request.status.as_str(),
        request.submitted_at,
        request.updated_at,
    )
}

pub(super) fn request_row(request: &Request) -> Value {
    json!({
        "id": request.id,
        "request_number": request.request_number,
        "title": request.title,
        "line_count": request.lines.len(),
        "needed_on": request.needed_on,
        "currency_code": request.currency_code,
        "category": request.category,
        "estimated_total": request.estimated_total().to_string(),
        "version": request.version,
        "approval_request_id": request.approval_request_id,
        "status": request.status.as_str(),
        "decision_reason": request.decision_reason,
        "custom_fields": request.custom_fields,
        "revision": revision(request),
    })
}

fn request_record(request: Request) -> Value {
    let estimated_total = request.estimated_total();
    json!({
        "id": request.id,
        "request_number": request.request_number,
        "status": request.status.as_str(),
        "revision": revision(&request),
        "version": request.version,
        "approval_request_id": request.approval_request_id,
        "submitted_by_user_id": request.submitted_by_user_id,
        "title": request.title,
        "justification": request.justification,
        "needed_on": request.needed_on,
        "currency_code": request.currency_code,
        "category": request.category,
        "estimated_total": estimated_total.to_string(),
        "custom_fields": request.custom_fields,
        "lines": request.lines.iter().map(line_record).collect::<Vec<_>>(),
    })
}

fn line_record(line: &RequestLine) -> Value {
    json!({
        "id": line.id, "line_number": line.line_number, "description": line.description,
        "external_item_ref": line.external_item_ref, "quantity": line.quantity.to_string(),
        "unit": line.unit,
        "estimated_unit_price": line.estimated_unit_price.map(|p| p.to_string()),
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
            estimated_unit_price: bilibi_agent_api::text_field(line, "estimated_unit_price"),
        })
        .collect()
}

fn custom_fields(input: &Value) -> Map<String, Value> {
    match &input["custom_fields"] {
        Value::Object(fields) => fields.clone(),
        _ => Map::new(),
    }
}

fn new_request(input: &Value) -> NewRequest {
    NewRequest {
        title: bilibi_agent_api::text_field(input, "title"),
        justification: bilibi_agent_api::text_field(input, "justification"),
        needed_on: bilibi_agent_api::text_field(input, "needed_on"),
        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
        category: bilibi_agent_api::text_field(input, "category"),
        lines: lines(input),
        custom_fields: custom_fields(input),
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
    let request = new_request(input);
    let prepared = if let Some(tx) = client.transaction() {
        requests::prepare_create(tx, None, scope, &request).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        requests::prepare_create(sql, None, scope, &request).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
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
    let reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Submit purchase request",
        "request_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let request = id(input, "request_id")?;
    let prepared = if let Some(tx) = client.transaction() {
        requests::prepare_submit(tx, scope.tenant(), company, request, false).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        requests::prepare_submit(sql, scope.tenant(), company, request, false).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    Ok(reviewed)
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
        |request| request_row(&request)
    )
}

async fn current_request(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    request: i64,
) -> Result<Request> {
    if let Some(tx) = client.transaction() {
        requests::get(tx, scope.tenant(), company, request).await
    } else {
        requests::get(
            client.sql_client().await.map_err(db)?,
            scope.tenant(),
            company,
            request,
        )
        .await
    }
    .map_err(db)?
    .ok_or(bilibi_agent_api::Error::NotFound)
}

async fn preview_decision(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    to: RequestStatus,
    summary: &str,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        APPROVE_REQUESTS,
        summary,
        "request_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let request = id(input, "request_id")?;
    let current = current_request(client, scope, company, request).await?;
    check_revision(input, &revision(&current))?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    sql_refusal(scope, requests::check_decide(scope, &current, to, &reason))?;
    reviewed["record"] = request_record(current);
    Ok(reviewed)
}

async fn preview_approve(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_decision(
        client,
        scope,
        input,
        RequestStatus::Approved,
        "Approve purchase request",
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
    preview_decision(
        client,
        scope,
        input,
        RequestStatus::Rejected,
        "Reject purchase request",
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
    let expected_revision = input["expected_revision"]
        .as_str()
        .ok_or_else(|| bilibi_agent_api::invalid("expected_revision", "is required to commit"))?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        APPROVE_REQUESTS,
        async {
            let current = requests::get(tx.sql(), scope.tenant(), company_id, request_id)
                .await?
                .ok_or(bilibi_database::Error::NotFound)?;
            if expected_revision != revision(&current) {
                return Err(bilibi_database::Error::Conflict);
            }
            requests::decide(tx, scope, company_id, request_id, to, &reason).await
        },
        request_record
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Cancel purchase request",
        "request_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let request = id(input, "request_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    let prepared = if let Some(tx) = client.transaction() {
        requests::prepare_cancel(tx, scope.tenant(), company, request, &reason, false).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        requests::prepare_cancel(sql, scope.tenant(), company, request, &reason, false).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    Ok(reviewed)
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
        |request| request_row(&request)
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
        "quantity": text_prop(), "unit": text_prop(),
        "estimated_unit_price": text_prop()
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","title"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "title": text_prop(), "justification": text_prop(), "needed_on": text_prop(),
        "currency_code": text_prop(), "category": text_prop(),
        "custom_fields":{"type":"object","additionalProperties":true,"x-bilibi-literal-json":true,"description":"Patch of tenant-defined values for record type purchase_request. Omit or send an empty object to store nothing."},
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

pub(crate) fn decision_schema() -> Value {
    super::support::decision_schema(reason_schema())
}
