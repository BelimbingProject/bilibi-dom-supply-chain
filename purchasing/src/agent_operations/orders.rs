//! Reviewed purchase-order operations other than amendment. Creates do not
//! publish order facts. Lifecycle transitions publish the same facts the
//! facade publishes, on this plan's transaction.
use super::support::{
    archived, check_revision, company_write, db, id, review, review_record, saved,
};
use crate::agent_handler;
use crate::order_events::{self};
use crate::order_lifecycle::{self};
use crate::orders::{self};
use crate::{
    NewOrder, NewOrderCharge, NewOrderLine, Order, OrderFromRequest, APPROVE_ORDERS, MANAGE_ORDERS,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};

pub(crate) const CREATE: &str = "supply_chain.purchasing.order.create";
pub(crate) const CREATE_FROM_REQUEST: &str = "supply_chain.purchasing.order.create_from_request";
pub(crate) const SUBMIT: &str = "supply_chain.purchasing.order.submit";
pub(crate) const APPROVE: &str = "supply_chain.purchasing.order.approve";
pub(crate) const RETURN: &str = "supply_chain.purchasing.order.return";
pub(crate) const SEND: &str = "supply_chain.purchasing.order.send";
pub(crate) const CLOSE: &str = "supply_chain.purchasing.order.close";
pub(crate) const CANCEL: &str = "supply_chain.purchasing.order.cancel";

pub(crate) fn revision(order: &Order) -> String {
    // A receipt can change line balances without updating the order header.
    let received = order
        .lines
        .iter()
        .map(|line| (line.id, line.received_quantity))
        .collect::<Vec<_>>();
    json!([
        order.status.as_str(),
        order.submitted_at,
        order.updated_at,
        received
    ])
    .to_string()
}

pub(super) fn order_record(order: &Order) -> Value {
    let mut value = orders::to_json(order);
    value["lines"] = json!(order
        .lines
        .iter()
        .map(|line| orders::line_json(order.id, line))
        .collect::<Vec<_>>());
    value["charges"] = json!(order
        .charges
        .iter()
        .map(|charge| orders::charge_json(order.id, charge))
        .collect::<Vec<_>>());
    value["subtotal"] = json!(order.subtotal.to_string());
    value["tax_total"] = json!(order.tax_total.to_string());
    value["total"] = json!(order.total.to_string());
    value["revision"] = json!(revision(order));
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
            unit_weight: bilibi_agent_api::text_field(line, "unit_weight"),
            tax_code_id: line["tax_code_id"].as_i64(),
        })
        .collect()
}

fn order_charges(value: &Value) -> Vec<NewOrderCharge> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|charge| NewOrderCharge {
            description: bilibi_agent_api::text_field(charge, "description"),
            charge_type: bilibi_agent_api::text_field(charge, "charge_type"),
            supplier_id: charge["supplier_id"].as_i64(),
            currency_code: bilibi_agent_api::text_field(charge, "currency_code"),
            amount: bilibi_agent_api::text_field(charge, "amount"),
            allocation_method: bilibi_agent_api::text_field(charge, "allocation_method"),
        })
        .collect()
}

fn custom_fields(input: &Value) -> Map<String, Value> {
    match &input["custom_fields"] {
        Value::Object(fields) => fields.clone(),
        _ => Map::new(),
    }
}

fn new_order(input: &Value) -> NewOrder {
    NewOrder {
        supplier_id: input["supplier_id"].as_i64(),
        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
        reference: bilibi_agent_api::text_field(input, "reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        expected_on: bilibi_agent_api::text_field(input, "expected_on"),
        lines: order_lines(&input["lines"]),
        charges: order_charges(&input["charges"]),
        custom_fields: custom_fields(input),
    }
}

fn from_request(input: &Value) -> OrderFromRequest {
    OrderFromRequest {
        supplier_id: input["supplier_id"].as_i64(),
        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
        ..OrderFromRequest::default()
    }
}

/// Gate, publish order facts, then save. A macro so the transition's future
/// borrows `tx` in the caller's async function.
macro_rules! order_write {
    ($tx:expr, $scope:expr, $company:expr, $order:expr, $capability:expr, $body:expr $(, $decision:expr)?) => {{
        if !super::guard::open($tx, $scope, $company, $capability)
            .await
            .map_err(db)?
        {
            return Err(archived());
        }
        $(
            let current = orders::get($tx.sql(), $scope.tenant(), $company, $order)
                .await.map_err(db)?
                .ok_or(bilibi_agent_api::Error::NotFound)?;
            check_revision($decision, &revision(&current))?;
        )?
        let before = order_events::before($tx, $company, $order)
            .await
            .map_err(db)?;
        let outcome = $body.await.map_err(db)?;
        order_events::publish(super::events()?, $tx, $company, before, &outcome)
            .await
            .map_err(db)?;
        saved($scope, Ok(outcome), |order| order_record(&order))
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
        |order| order_record(&order)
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
        |order| order_record(&order)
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

async fn current_order(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    order: i64,
) -> Result<Order> {
    if let Some(tx) = client.transaction() {
        orders::get(tx, scope.tenant(), company, order).await
    } else {
        orders::get(
            client.sql_client().await.map_err(db)?,
            scope.tenant(),
            company,
            order,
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
    capability: &str,
    summary: &str,
) -> Result<Value> {
    let mut reviewed = preview_transition(client, scope, input, capability, summary).await?;
    let company = id(input, "company_id")?;
    let order = id(input, "order_id")?;
    let current = current_order(client, scope, company, order).await?;
    check_revision(input, &revision(&current))?;
    reviewed["record"] = order_record(&current);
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
        order_lifecycle::approve(tx, scope, company_id, order_id, &reason),
        input
    )
}

async fn preview_return(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_decision(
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
        order_lifecycle::return_to_draft(tx, scope, company_id, order_id, &reason),
        input
    )
}

async fn preview_send(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    preview_decision(client, scope, input, MANAGE_ORDERS, "Send purchase order").await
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
        order_lifecycle::send(tx, scope, company_id, order_id),
        input
    )
}

async fn preview_close(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    preview_decision(client, scope, input, MANAGE_ORDERS, "Close purchase order").await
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
        order_lifecycle::close(tx, scope, company_id, order_id, &reason),
        input
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let reviewed =
        preview_transition(client, scope, input, MANAGE_ORDERS, "Cancel purchase order").await?;
    let company = id(input, "company_id")?;
    let order = current_order(client, scope, company, id(input, "order_id")?).await?;
    order_lifecycle::check_cancellation(client, scope, company, &order)
        .await
        .map_err(db)?
        .map_err(|reason| super::support::refusal(scope, reason))?;
    Ok(reviewed)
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
        "unit_weight": text_prop(),
        "tax_code_id":{"type":"integer","minimum":1}
    }})
}

fn charge_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "description": text_prop(), "charge_type": text_prop(),
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop(), "amount": text_prop(),
        "allocation_method":{"type":"string","enum":["value","quantity","weight"]}
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","currency_code"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop(), "reference": text_prop(), "notes": text_prop(),
        "expected_on": text_prop(),
        "custom_fields":{"type":"object","additionalProperties":true,"x-bilibi-literal-json":true,"description":"Patch of tenant-defined values for record type purchase_order. Omit or send an empty object to store nothing."},
        "lines":{"type":"array","items": line_schema()},
        "charges":{"type":"array","items": charge_schema()}
    }})
}

pub(crate) fn from_request_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id","currency_code"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop()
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

pub(crate) fn decision_schema() -> Value {
    super::support::decision_schema(reason_schema())
}

pub(crate) fn send_schema() -> Value {
    super::support::decision_schema(id_schema())
}
