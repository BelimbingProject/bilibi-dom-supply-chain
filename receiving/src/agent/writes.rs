//! Configure, save, post, cancel and reverse. Each calls the private
//! lifecycle write on the plan's transaction.
use super::service;
use super::support::agent_handler;
use super::support::{company_write, id, review, review_record};
use crate::lifecycle::{self};
use crate::{
    NewReceipt, NewReceiptLine, Receipt, Reversal, Settings, CONFIGURE, MANAGE_RECEIPTS,
    POST_RECEIPTS,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const CONFIGURE_KEY: &str = "supply_chain.receiving.configure";
pub(crate) const CREATE: &str = "supply_chain.receiving.receipt.create";
pub(crate) const POST: &str = "supply_chain.receiving.receipt.post";
pub(crate) const CANCEL: &str = "supply_chain.receiving.receipt.cancel";
pub(crate) const REVERSE: &str = "supply_chain.receiving.receipt.reverse";

fn settings_record(settings: Settings) -> Value {
    json!({
        "over_receipt_tolerance_percent": settings.over_receipt_tolerance_percent.to_string(),
        "set_by_user_id": settings.set_by_user_id,
        "set_by_impersonator_id": settings.set_by_impersonator_id,
    })
}

fn receipt_record(receipt: Receipt) -> Value {
    json!({
        "id": receipt.id,
        "receipt_number": receipt.receipt_number,
        "kind": receipt.kind.as_str(),
        "status": receipt.status.as_str(),
        "order_id": receipt.order_id,
        "order_number": receipt.order_number,
    })
}

fn received_on(input: &Value) -> Option<String> {
    match input.get("received_on") {
        None | Some(Value::Null) => None,
        Some(_) => Some(bilibi_agent_api::text_field(input, "received_on")),
    }
}

fn lines(input: &Value) -> Vec<NewReceiptLine> {
    input
        .get("lines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|line| NewReceiptLine {
            order_line_id: line["order_line_id"].as_i64().unwrap_or(0),
            received_quantity: bilibi_agent_api::text_field(line, "received_quantity"),
            rejected_quantity: bilibi_agent_api::text_field(line, "rejected_quantity"),
            rejection_reason: bilibi_agent_api::text_field(line, "rejection_reason"),
        })
        .collect()
}

fn new_receipt(input: &Value, order_id: i64) -> NewReceipt {
    NewReceipt {
        order_id,
        received_on: received_on(input),
        supplier_reference: bilibi_agent_api::text_field(input, "supplier_reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        lines: lines(input),
    }
}

fn reversal(input: &Value) -> Reversal {
    // The receipt page sends only the reason. The received date stays the
    // operation's own UTC today, and the reversal does not take a note.
    Reversal {
        reason: bilibi_agent_api::text_field(input, "reason"),
        received_on: None,
        notes: String::new(),
    }
}

async fn preview_configure(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        CONFIGURE,
        "Set over-receipt tolerance",
    )
    .await?;
    reviewed["over_receipt_tolerance_percent"] = json!(bilibi_agent_api::text_field(
        input,
        "over_receipt_tolerance_percent"
    ));
    Ok(reviewed)
}

async fn commit_configure(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let percent = bilibi_agent_api::text_field(input, "over_receipt_tolerance_percent");
    company_write!(
        tx,
        scope,
        company_id,
        CONFIGURE,
        lifecycle::configure(tx, scope, company_id, &percent),
        settings_record
    )
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_RECEIPTS,
        "Save a goods receipt",
        "order_id",
    )
    .await?;
    reviewed["lines"] = json!(input.get("lines").cloned().unwrap_or(json!([])));
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let receipt = new_receipt(input, order_id);
    let service = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_RECEIPTS,
        lifecycle::create(service, tx, scope, company_id, &receipt),
        receipt_record
    )
}

async fn preview_post(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        POST_RECEIPTS,
        "Post a goods receipt",
        "receipt_id",
    )
    .await
}

async fn commit_post(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let receipt_id = id(input, "receipt_id")?;
    let service = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        POST_RECEIPTS,
        lifecycle::post(service, tx, scope, company_id, receipt_id),
        receipt_record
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
        MANAGE_RECEIPTS,
        "Cancel a goods receipt",
        "receipt_id",
    )
    .await
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let receipt_id = id(input, "receipt_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_RECEIPTS,
        lifecycle::cancel(tx, scope, company_id, receipt_id, &reason),
        receipt_record
    )
}

async fn preview_reverse(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        POST_RECEIPTS,
        "Reverse a goods receipt",
        "receipt_id",
    )
    .await
}

async fn commit_reverse(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let receipt_id = id(input, "receipt_id")?;
    let reversal = reversal(input);
    let service = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        POST_RECEIPTS,
        lifecycle::reverse(service, tx, scope, company_id, receipt_id, &reversal),
        receipt_record
    )
}

agent_handler!(Configure, preview_configure, commit_configure);
agent_handler!(Create, preview_create, commit_create);
agent_handler!(Post, preview_post, commit_post);
agent_handler!(Cancel, preview_cancel, commit_cancel);
agent_handler!(Reverse, preview_reverse, commit_reverse);

pub(crate) static CONFIGURE_OP: Configure = Configure;
pub(crate) static CREATE_OP: Create = Create;
pub(crate) static POST_OP: Post = Post;
pub(crate) static CANCEL_OP: Cancel = Cancel;
pub(crate) static REVERSE_OP: Reverse = Reverse;

fn text_prop() -> Value {
    json!({"type":"string"})
}

fn line_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "order_line_id":{"type":"integer","minimum":1},
        "received_quantity": text_prop(),
        "rejected_quantity": text_prop(),
        "rejection_reason": text_prop()
    }})
}

pub(crate) fn configure_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","over_receipt_tolerance_percent"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "over_receipt_tolerance_percent": text_prop()
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1},
        "received_on": text_prop(),
        "supplier_reference": text_prop(),
        "notes": text_prop(),
        "lines":{"type":"array","items": line_schema()}
    }})
}

pub(crate) fn post_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","receipt_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "receipt_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn cancel_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","receipt_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "receipt_id":{"type":"integer","minimum":1},
        "reason": text_prop()
    }})
}

pub(crate) fn reverse_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","receipt_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "receipt_id":{"type":"integer","minimum":1},
        "reason": text_prop()
    }})
}
