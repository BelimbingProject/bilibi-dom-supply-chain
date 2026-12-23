//! Configure, save, record opening receipts, post, cancel and reverse. Each
//! calls the private write on the plan's transaction.
use super::support::agent_handler;
use super::support::{company_write, db, id, review, review_record};
use super::{reads, service};
use crate::{lifecycle, opening, records, validate};
use crate::{
    NewOpeningReceipt, NewReceipt, NewReceiptLine, OpeningReceipt, Receipt, Refusal, Reversal,
    CONFIGURE, MANAGE_RECEIPTS, POST_RECEIPTS, RECORD_OPENING,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_supply_chain_purchasing::Order;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) const CONFIGURE_KEY: &str = "supply_chain.receiving.configure";
pub(crate) const CREATE: &str = "supply_chain.receiving.receipt.create";
pub(crate) const RECORD_OPENING_KEY: &str = "supply_chain.receiving.receipt.record_opening";
pub(crate) const POST: &str = "supply_chain.receiving.receipt.post";
pub(crate) const CANCEL: &str = "supply_chain.receiving.receipt.cancel";
pub(crate) const REVERSE: &str = "supply_chain.receiving.receipt.reverse";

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
    input
        .get("received_on")
        .map(|_| bilibi_agent_api::text_field(input, "received_on"))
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
            unit_weight: bilibi_agent_api::text_field(line, "unit_weight"),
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
    let percent = bilibi_agent_api::text_field(input, "over_receipt_tolerance_percent");
    if let Err(error) = validate::tolerance(&percent) {
        return Err(super::support::refusal(
            scope,
            Refusal::Invalid(vec![error]),
        ));
    }
    reviewed["over_receipt_tolerance_percent"] = json!(percent);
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
        reads::settings_record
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
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let receipt = new_receipt(input, order_id);
    let service = service()?;
    let prepared = if let Some(tx) = client.transaction() {
        lifecycle::prepare_create(service, tx, scope, company_id, &receipt).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        lifecycle::prepare_create(service, sql, scope, company_id, &receipt).await
    }
    .map_err(db)?;
    if let Err(reason) = prepared {
        return Err(super::support::refusal(scope, reason));
    }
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

fn new_opening(input: &Value, order_id: i64) -> NewOpeningReceipt {
    NewOpeningReceipt {
        reference: bilibi_agent_api::text_field(input, "reference"),
        receipt: new_receipt(input, order_id),
    }
}

fn opening_record(saved: OpeningReceipt) -> Value {
    let reversed_by = saved.receipt.reversed_by_receipt_number;
    let reference = saved.receipt.opening_reference.clone();
    let mut record = receipt_record(saved.receipt);
    record["opening"] = json!(true);
    record["opening_reference"] = json!(reference);
    record["already_recorded"] = json!(saved.already_recorded);
    record["reversed_by_receipt_number"] = json!(reversed_by);
    record
}

async fn preview_opening(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        RECORD_OPENING,
        "Record an opening receipt",
        "order_id",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let receipt = new_opening(input, id(input, "order_id")?);
    let service = service()?;
    let prepared = if let Some(tx) = client.transaction() {
        opening::prepare(service, tx, scope, company_id, &receipt).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        opening::prepare(service, sql, scope, company_id, &receipt).await
    }
    .map_err(db)?;
    let (recorded, order_opening) = match prepared {
        Ok(opening::Prepared::New { order_opening, .. }) => (None, order_opening),
        Ok(opening::Prepared::Recorded(receipt)) => (Some(receipt.receipt_number), false),
        Err(reason) => return Err(super::support::refusal(scope, reason)),
    };
    reviewed["reference"] = json!(receipt.reference.trim());
    reviewed["received_on"] = json!(receipt.receipt.received_on);
    reviewed["lines"] = json!(input.get("lines").cloned().unwrap_or(json!([])));
    reviewed["already_recorded"] = json!(recorded.is_some());
    reviewed["recorded_receipt_number"] = json!(recorded);
    reviewed["effect"] = json!(if recorded.is_some() {
        "This reference is already recorded. Nothing changes."
    } else if order_opening {
        "The opening order counts these goods as received. No bill can be matched and stock does not change."
    } else {
        "The order counts these goods as received, so a bill can be matched. Stock does not change."
    });
    Ok(reviewed)
}

async fn commit_opening(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let receipt = new_opening(input, id(input, "order_id")?);
    let service = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        RECORD_OPENING,
        opening::record(service, tx, scope, company_id, &receipt),
        opening_record
    )
}

pub(crate) async fn post_revision(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    receipt: &Receipt,
    order: &Order,
) -> bilibi_database::Result<String> {
    let settings_version = if lifecycle::accepted(receipt).next().is_some() {
        records::settings_version(sql, tenant, company).await?
    } else {
        None
    };
    let quantities = order
        .lines
        .iter()
        .map(|line| {
            json!([
                line.id,
                line.quantity.to_string(),
                line.received_quantity.to_string()
            ])
        })
        .collect::<Vec<_>>();
    let facts = json!([
        reads::receipt_json(receipt),
        receipt.updated_at,
        order.status.as_str(),
        order.amendment_count,
        order.updated_at,
        quantities,
        settings_version,
    ]);
    Ok(Sha256::digest(facts.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

async fn receipt_for_order_change(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company: i64,
    receipt_id: i64,
) -> bilibi_database::Result<Receipt> {
    let receipt = records::get(sql, scope.tenant(), company, receipt_id, false)
        .await?
        .ok_or(bilibi_database::Error::NotFound)?;
    if lifecycle::accepted(&receipt).next().is_some() {
        crate::authorize(
            sql,
            scope,
            company,
            bilibi_supply_chain_purchasing::RECEIVE_ORDERS,
        )
        .await?;
    }
    Ok(receipt)
}

async fn post_facts(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company: i64,
    receipt_id: i64,
    input: &Value,
) -> bilibi_database::Result<Value> {
    let receipt = receipt_for_order_change(sql, scope, company, receipt_id).await?;
    let order = service()
        .map_err(|_| bilibi_database::Error::Internal)?
        .purchasing
        .get_order_on(sql, scope, company, receipt.order_id)
        .await?
        .ok_or(bilibi_database::Error::NotFound)?;
    let revision = post_revision(sql, scope.tenant(), company, &receipt, &order).await?;
    if input["expected_revision"].as_str() != Some(revision.as_str()) {
        return Err(bilibi_database::Error::Conflict);
    }
    Ok(json!({
        "receipt": reads::receipt_json(&receipt),
        "order_status": order.status.as_str(),
        "order_lines": order.lines.iter().map(|line| json!({
            "id": line.id, "line_number": line.line_number, "description": line.description,
            "unit": line.unit, "ordered_quantity": line.quantity.to_string(),
            "received_quantity": line.received_quantity.to_string(),
        })).collect::<Vec<_>>(),
    }))
}

async fn preview_post(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        POST_RECEIPTS,
        "Post a goods receipt",
        "receipt_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let receipt = id(input, "receipt_id")?;
    let service = service()?;
    let (facts, prepared) = if let Some(tx) = client.transaction() {
        (
            post_facts(tx, scope, company, receipt, input)
                .await
                .map_err(db)?,
            lifecycle::prepare_post(service, tx, scope, company, receipt)
                .await
                .map_err(db)?,
        )
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        (
            post_facts(sql, scope, company, receipt, input)
                .await
                .map_err(db)?,
            lifecycle::prepare_post(service, sql, scope, company, receipt)
                .await
                .map_err(db)?,
        )
    };
    if let Err(reason) = prepared {
        return Err(super::support::refusal(scope, reason));
    }
    reviewed["record"] = facts;
    Ok(reviewed)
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
        async {
            post_facts(tx.sql(), scope, company_id, receipt_id, input).await?;
            lifecycle::post(service, tx, scope, company_id, receipt_id).await
        },
        receipt_record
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
        MANAGE_RECEIPTS,
        "Cancel a goods receipt",
        "receipt_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let receipt = id(input, "receipt_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    let prepared = if let Some(tx) = client.transaction() {
        lifecycle::prepare_cancel(tx, scope, company, receipt, &reason).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        lifecycle::prepare_cancel(sql, scope, company, receipt, &reason).await
    }
    .map_err(db)?;
    if let Err(reason) = prepared {
        return Err(super::support::refusal(scope, reason));
    }
    Ok(reviewed)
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
    let reviewed = review_record(
        client,
        scope,
        input,
        POST_RECEIPTS,
        "Reverse a goods receipt",
        "receipt_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let receipt = id(input, "receipt_id")?;
    let reversal = reversal(input);
    let service = service()?;
    let prepared = if let Some(tx) = client.transaction() {
        lifecycle::prepare_reverse(service, tx, scope, company, receipt, &reversal).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        lifecycle::prepare_reverse(service, sql, scope, company, receipt, &reversal).await
    }
    .map_err(db)?;
    if let Err(reason) = prepared {
        return Err(super::support::refusal(scope, reason));
    }
    Ok(reviewed)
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
agent_handler!(RecordOpening, preview_opening, commit_opening);
agent_handler!(Post, preview_post, commit_post);
agent_handler!(Cancel, preview_cancel, commit_cancel);
agent_handler!(Reverse, preview_reverse, commit_reverse);

pub(crate) static CONFIGURE_OP: Configure = Configure;
pub(crate) static CREATE_OP: Create = Create;
pub(crate) static RECORD_OPENING_OP: RecordOpening = RecordOpening;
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
        "rejection_reason": text_prop(),
        "unit_weight": text_prop()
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

pub(crate) fn opening_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id","reference","received_on","lines"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1},
        "reference":{"type":"string","description":"The receipt number or ID in the previous system, at most 100 characters. The same reference records once in a company."},
        "received_on":{"type":"string","description":"The day the goods arrived, YYYY-MM-DD, not in the future."},
        "supplier_reference": text_prop(),
        "notes": text_prop(),
        "lines":{"type":"array","items": line_schema()}
    }})
}

pub(crate) fn post_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","receipt_id","expected_revision"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "receipt_id":{"type":"integer","minimum":1},
        "expected_revision":{"type":"string","description":"The posting_revision from the draft receipt detail."}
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
