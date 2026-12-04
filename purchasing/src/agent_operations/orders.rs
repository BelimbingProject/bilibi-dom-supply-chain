//! Reviewed purchase-order operations other than amendment. Creates do not
//! publish order facts. Lifecycle transitions publish the same facts the
//! facade publishes, on this plan's transaction.
use super::support::{archived, company_write, db, id, review, review_record, saved};
use crate::agent_handler;
use crate::order_events::{self};
use crate::order_lifecycle::{self};
use crate::orders::{self};
use crate::{NewOrder, NewOrderLine, Order, OrderFromRequest, APPROVE_ORDERS, MANAGE_ORDERS};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const CREATE: &str = "supply_chain.purchasing.order.create";
pub(crate) const CREATE_FROM_REQUEST: &str = "supply_chain.purchasing.order.create_from_request";
pub(crate) const SUBMIT: &str = "supply_chain.purchasing.order.submit";
pub(crate) const APPROVE: &str = "supply_chain.purchasing.order.approve";
pub(crate) const RETURN: &str = "supply_chain.purchasing.order.return";
pub(crate) const SEND: &str = "supply_chain.purchasing.order.send";
pub(crate) const CLOSE: &str = "supply_chain.purchasing.order.close";
pub(crate) const CANCEL: &str = "supply_chain.purchasing.order.cancel";

fn order_record(order: Order) -> Value {
    let mut value = orders::to_json(&order);
    value["lines"] = json!(order
        .lines
        .iter()
        .map(|line| orders::line_json(order.id, line))
        .collect::<Vec<_>>());
    value["subtotal"] = json!(order.subtotal.to_string());
    value["tax_total"] = json!(order.tax_total.to_string());
    value["total"] = json!(order.total.to_string());
    value
}

fn order_lines(value: &Value) -> Vec<NewOrderLine> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| NewOrderLine {
            description: bilibi_agent_api::text_field(line, "description"),
            external_item_ref: bilibi_agent_api::text_field(line, "external_item_ref"),
            quantity: bilibi_agent_api::text_field(line, "quantity"),
            unit: bilibi_agent_api::text_field(line, "unit"),
            unit_price: bilibi_agent_api::text_field(line, "unit_price"),
            tax_code_id: line["tax_code_id"].as_i64(),
        })
        .collect()
}

fn header(input: &Value) -> (Option<i64>, String, String, String, String) {
    (
        input.get("supplier_id").and_then(Value::as_i64),
        bilibi_agent_api::text_field(input, "currency_code"),
        bilibi_agent_api::text_field(input, "reference"),
        bilibi_agent_api::text_field(input, "notes"),
        bilibi_agent_api::text_field(input, "expected_on"),
    )
}

fn new_order(input: &Value) -> NewOrder {
    let (supplier_id, currency_code, reference, notes, expected_on) = header(input);
    NewOrder {
        supplier_id,
        currency_code,
        reference,
        notes,
        expected_on,
        lines: order_lines(&input["lines"]),
    }
}

fn from_request(input: &Value) -> OrderFromRequest {
    let (supplier_id, currency_code, reference, notes, expected_on) = header(input);
    OrderFromRequest {
        supplier_id,
        currency_code,
        reference,
        notes,
        expected_on,
        lines: input.get("lines").and_then(|lines| {
            if lines.is_null() {
                None
            } else {
                Some(order_lines(lines))
            }
        }),
    }
}

/// Gate, publish order facts, then save. A macro so the transition's future
/// borrows `tx` in the caller's async function.
macro_rules! order_write {
    ($tx:expr, $scope:expr, $company:expr, $order:expr, $capability:expr, $body:expr) => {{
        if !super::guard::open($tx, $scope, $company, $capability)
            .await
            .map_err(db)?
        {
            return Err(archived());
        }
        let before = order_events::before($tx, $company, $order)
            .await
            .map_err(db)?;
        let outcome = $body.await.map_err(db)?;
        order_events::publish(super::events()?, $tx, $company, before, &outcome)
            .await
            .map_err(db)?;
        let can_view = super::support::can_view_sql($tx.sql(), $scope, $company).await?;
        saved(Ok(outcome), order_record, can_view)
    }};
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, MANAGE_ORDERS, "Save purchase order").await?;
    if let Some(supplier_id) = input.get("supplier_id").and_then(Value::as_i64) {
        reviewed["supplier_id"] = json!(supplier_id);
    }
    reviewed["currency_code"] = json!(bilibi_agent_api::text_field(input, "currency_code"));
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order = new_order(input);
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_ORDERS,
        order_lifecycle::create(tx, scope, company_id, &order),
        order_record
    )
}

async fn preview_from_request(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_ORDERS,
        "Order an approved request",
        "request_id",
    )
    .await?;
    reviewed["currency_code"] = json!(bilibi_agent_api::text_field(input, "currency_code"));
    Ok(reviewed)
}

async fn commit_from_request(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let order = from_request(input);
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_ORDERS,
        order_lifecycle::create_from_request(tx, scope, company_id, request_id, &order),
        order_record
    )
}

async fn preview_transition(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    capability: &str,
    summary: &str,
) -> Result<Value> {
    review_record(client, scope, input, capability, summary, "order_id").await
}

async fn preview_submit(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_transition(client, scope, input, MANAGE_ORDERS, "Submit purchase order").await
}

async fn commit_submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        MANAGE_ORDERS,
        order_lifecycle::submit(tx, scope, company_id, order_id)
    )
}

async fn preview_approve(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_transition(
        client,
        scope,
        input,
        APPROVE_ORDERS,
        "Approve purchase order",
    )
    .await
}

async fn commit_approve(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        APPROVE_ORDERS,
        order_lifecycle::approve(tx, scope, company_id, order_id, &reason)
    )
}

async fn preview_return(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_transition(
        client,
        scope,
        input,
        APPROVE_ORDERS,
        "Return purchase order",
    )
    .await
}

async fn commit_return(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        APPROVE_ORDERS,
        order_lifecycle::return_to_draft(tx, scope, company_id, order_id, &reason)
    )
}

async fn preview_send(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    preview_transition(client, scope, input, MANAGE_ORDERS, "Send purchase order").await
}

async fn commit_send(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        MANAGE_ORDERS,
        order_lifecycle::send(tx, scope, company_id, order_id)
    )
}

async fn preview_close(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_transition(client, scope, input, MANAGE_ORDERS, "Close purchase order").await
}

async fn commit_close(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        MANAGE_ORDERS,
        order_lifecycle::close(tx, scope, company_id, order_id, &reason)
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_transition(client, scope, input, MANAGE_ORDERS, "Cancel purchase order").await
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        MANAGE_ORDERS,
        order_lifecycle::cancel(tx, scope, company_id, order_id, &reason)
    )
}

agent_handler!(OrderCreate, preview_create, commit_create);
agent_handler!(
    OrderFromRequestOp,
    preview_from_request,
    commit_from_request
);
agent_handler!(OrderSubmit, preview_submit, commit_submit);
agent_handler!(OrderApprove, preview_approve, commit_approve);
agent_handler!(OrderReturn, preview_return, commit_return);
agent_handler!(OrderSend, preview_send, commit_send);
agent_handler!(OrderClose, preview_close, commit_close);
agent_handler!(OrderCancel, preview_cancel, commit_cancel);

pub(crate) static ORDER_CREATE: OrderCreate = OrderCreate;
pub(crate) static ORDER_FROM_REQUEST: OrderFromRequestOp = OrderFromRequestOp;
pub(crate) static ORDER_SUBMIT: OrderSubmit = OrderSubmit;
pub(crate) static ORDER_APPROVE: OrderApprove = OrderApprove;
pub(crate) static ORDER_RETURN: OrderReturn = OrderReturn;
pub(crate) static ORDER_SEND: OrderSend = OrderSend;
pub(crate) static ORDER_CLOSE: OrderClose = OrderClose;
pub(crate) static ORDER_CANCEL: OrderCancel = OrderCancel;

fn text_prop() -> Value {
    json!({"type":"string"})
}

fn line_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "description": text_prop(), "external_item_ref": text_prop(),
        "quantity": text_prop(), "unit": text_prop(), "unit_price": text_prop(),
        "tax_code_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","currency_code"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop(), "reference": text_prop(), "notes": text_prop(),
        "expected_on": text_prop(),
        "lines":{"type":"array","items": line_schema()}
    }})
}

pub(crate) fn from_request_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id","currency_code"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop(), "reference": text_prop(), "notes": text_prop(),
        "expected_on": text_prop(),
        "lines":{"type":"array","items": line_schema()}
    }})
}

pub(crate) fn id_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn reason_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1},
        "reason": text_prop()
    }})
}
