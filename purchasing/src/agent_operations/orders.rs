//! Reviewed purchase-order operations other than amendment. Creates do not
//! publish order facts. Lifecycle transitions publish the same facts the
//! facade publishes, on this plan's transaction.
use super::support::{
    archived, check_pricing, check_revision, db, id, review, review_record, saved, sql_refusal,
};
use crate::agent_handler;
use crate::money;
use crate::order_events::{self};
use crate::order_lifecycle::{self};
use crate::orders::{self};
use crate::{
    NewOrder, NewOrderCharge, NewOrderLine, Order, OrderChanges, OrderFromRequest, MANAGE_ORDERS,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub(crate) const CREATE: &str = "supply_chain.purchasing.order.create";
pub(crate) const UPDATE: &str = "supply_chain.purchasing.order.update";
pub(crate) const CREATE_FROM_REQUEST: &str = "supply_chain.purchasing.order.create_from_request";
pub(crate) const SUBMIT: &str = "supply_chain.purchasing.order.submit";
pub(crate) const SEND: &str = "supply_chain.purchasing.order.send";
pub(crate) const CLOSE: &str = "supply_chain.purchasing.order.close";
pub(crate) const CANCEL: &str = "supply_chain.purchasing.order.cancel";

pub(crate) fn revision(order: &Order) -> String {
    // Include header facts, charges and line balances so same-second draft
    // edits and receipts always invalidate a stale revision.
    let received = order
        .lines
        .iter()
        .map(|line| (line.id, line.received_quantity))
        .collect::<Vec<_>>();
    let charges = order.charges.iter().map(|c| c.id).collect::<Vec<_>>();
    let digest = Sha256::digest(
        json!([
            order.status.as_str(),
            order.version,
            order.submitted_at,
            order.updated_at,
            order.supplier_id,
            &order.currency_code,
            &order.reference,
            order.confirmation_requested,
            &order.deliver_to,
            &order.notes,
            &order.expected_on,
            &order.custom_fields,
            charges,
            received
        ])
        .to_string(),
    );
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn order_record(order: &Order) -> Value {
    let mut value = orders::to_json(order);
    value["lines"] = json!(order
        .lines
        .iter()
        .map(|line| orders::priced_line_json(order.id, line))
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

pub(super) fn order_lines(value: &Value) -> Vec<NewOrderLine> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| NewOrderLine {
            requested_on: line["requested_on"].as_str().map(str::to_owned),
            confirmed_on: line["confirmed_on"].as_str().map(str::to_owned),
            description: bilibi_agent_api::text_field(line, "description"),
            external_item_ref: bilibi_agent_api::text_field(line, "external_item_ref"),
            quantity: bilibi_agent_api::text_field(line, "quantity"),
            unit: bilibi_agent_api::text_field(line, "unit"),
            unit_price: bilibi_agent_api::text_field(line, "unit_price"),
            unit_weight: bilibi_agent_api::text_field(line, "unit_weight"),
            tax_code_id: line["tax_code_id"].as_i64(),
            already_billed_quantity: String::new(),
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
        deliver_to: bilibi_agent_api::text_field(input, "deliver_to"),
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
        deliver_to: bilibi_agent_api::text_field(input, "deliver_to"),
        expected_on: bilibi_agent_api::text_field(input, "expected_on"),
        ..OrderFromRequest::default()
    }
}

fn order_changes(input: &Value) -> OrderChanges {
    let text_opt = |field| input.get(field).and_then(Value::as_str).map(str::to_owned);
    OrderChanges {
        supplier_id: input["supplier_id"].as_i64(),
        currency_code: text_opt("currency_code"),
        reference: text_opt("reference"),
        notes: text_opt("notes"),
        deliver_to: text_opt("deliver_to"),
        expected_on: text_opt("expected_on"),
        lines: input.get("lines").map(order_lines),
        charges: input.get("charges").map(order_charges),
        custom_fields: custom_fields(input),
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
            let current = orders::get($tx.sql(), $scope, $company, $order)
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

/// Puts the reviewed lines and their totals on `review`, as saving them would.
pub(super) fn preview_lines(review: &mut Value, lines: &[orders::ValidLine], minor_units: u32) {
    let mut totals = money::Totals::default();
    review["lines"] = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let (line_total, tax_amount) =
                totals.add(line.quantity, line.unit_price, line.tax_rate, minor_units);
            json!({
                "line_number": index + 1,
                "requested_on": line.requested_on, "confirmed_on": line.confirmed_on,
                "description": line.description,
                "external_item_ref": line.external_item_ref,
                "quantity": line.quantity.normalize().to_string(),
                "already_billed_quantity": line.already_billed_quantity.normalize().to_string(),
                "unit": line.unit,
                "unit_price": line.unit_price.normalize().to_string(),
                "unit_weight": line.unit_weight.map(|weight| weight.normalize().to_string()),
                "tax_code_id": line.tax_code_id,
                "tax_rate": line.tax_rate.map(|rate| rate.normalize().to_string()),
                "price_agreement_id": line.price_agreement_id,
                "line_total": line_total.to_string(),
                "tax_amount": tax_amount.to_string(),
            })
        })
        .collect();
    for (key, amount) in [
        ("subtotal", totals.subtotal),
        ("tax_total", totals.tax_total),
        ("total", totals.total),
    ] {
        review[key] = json!(money::round(amount, minor_units).to_string());
    }
}

/// [`preview_lines`] at the decimals of the order's currency.
pub(super) async fn preview_order_lines(
    client: &dyn OperationClient,
    scope: &Scope,
    review: &mut Value,
    lines: &[orders::ValidLine],
    currency_code: &str,
) -> Result<()> {
    let mut units = money::MinorUnits::default();
    let minor_units = match client.transaction() {
        Some(tx) => units.of(tx, scope, currency_code).await,
        None => {
            let sql = client.sql_client().await.map_err(db)?;
            units.of(sql, scope, currency_code).await
        }
    }
    .map_err(db)?;
    preview_lines(review, lines, minor_units);
    Ok(())
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, MANAGE_ORDERS, "Save purchase order").await?;
    let company_id = id(input, "company_id")?;
    let order = new_order(input);
    let prepared = if let Some(tx) = client.transaction() {
        order_lifecycle::prepare_insert(
            tx,
            None,
            scope,
            company_id,
            &order,
            orders::LineSource::Entered,
        )
        .await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        order_lifecycle::prepare_insert(
            sql,
            None,
            scope,
            company_id,
            &order,
            orders::LineSource::Entered,
        )
        .await
    }
    .map_err(db)?;
    let prepared = sql_refusal(scope, prepared)?;
    let pricing = orders::pricing_revision(&prepared.lines);
    check_pricing(input, &pricing)?;
    preview_order_lines(
        client,
        scope,
        &mut reviewed,
        &prepared.lines,
        &prepared.currency_code,
    )
    .await?;
    reviewed["deliver_to"] = json!(prepared.header.deliver_to);
    reviewed["expected_on"] = json!(prepared.header.expected_on);
    reviewed["supplier_id"] = json!(prepared.supplier_id);
    reviewed["currency_code"] = json!(prepared.currency_code);
    reviewed["pricing_revision"] = json!(pricing);
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order = new_order(input);
    if !super::guard::open(tx, scope, company_id, MANAGE_ORDERS)
        .await
        .map_err(db)?
    {
        return Err(archived());
    }
    if input.get("expected_pricing").is_some() {
        let prepared = order_lifecycle::prepare_insert(
            tx.sql(),
            Some(tx.sql()),
            scope,
            company_id,
            &order,
            orders::LineSource::Entered,
        )
        .await
        .map_err(db)?;
        let prepared = sql_refusal(scope, prepared)?;
        check_pricing(input, &orders::pricing_revision(&prepared.lines))?;
    }
    saved(
        scope,
        order_lifecycle::create(tx, scope, company_id, &order).await,
        |order| order_record(&order),
    )
}

async fn preview_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_ORDERS,
        "Edit draft purchase order",
        "order_id",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let current = current_order(client, scope, company_id, order_id).await?;
    check_revision(input, &revision(&current))?;
    let changes = order_changes(input);
    let prepared = if let Some(tx) = client.transaction() {
        order_lifecycle::prepare_update(tx, None, scope, company_id, &current, &changes).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        order_lifecycle::prepare_update(sql, None, scope, company_id, &current, &changes).await
    }
    .map_err(db)?;
    let prepared = sql_refusal(scope, prepared)?;
    if let Some(lines) = &prepared.lines {
        let pricing = orders::pricing_revision(lines);
        check_pricing(input, &pricing)?;
        preview_order_lines(client, scope, &mut reviewed, lines, &prepared.currency_code).await?;
        reviewed["pricing_revision"] = json!(pricing);
    }
    reviewed["supplier_id"] = json!(prepared.supplier_id);
    reviewed["currency_code"] = json!(prepared.currency_code);
    reviewed["reference"] = json!(prepared.header.reference);
    reviewed["notes"] = json!(prepared.header.notes);
    reviewed["deliver_to"] = json!(prepared.header.deliver_to);
    reviewed["expected_on"] = json!(prepared.header.expected_on);
    reviewed["record"] = order_record(&current);
    Ok(reviewed)
}

async fn commit_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let changes = order_changes(input);
    if !super::guard::open(tx, scope, company_id, MANAGE_ORDERS)
        .await
        .map_err(db)?
    {
        return Err(archived());
    }
    let current = orders::get(tx.sql(), scope, company_id, order_id)
        .await
        .map_err(db)?
        .ok_or(bilibi_agent_api::Error::NotFound)?;
    check_revision(input, &revision(&current))?;
    if input.get("expected_pricing").is_some() && changes.lines.is_some() {
        let prepared = order_lifecycle::prepare_update(
            tx.sql(),
            Some(tx.sql()),
            scope,
            company_id,
            &current,
            &changes,
        )
        .await
        .map_err(db)?;
        let prepared = sql_refusal(scope, prepared)?;
        if let Some(lines) = &prepared.lines {
            check_pricing(input, &orders::pricing_revision(lines))?;
        }
    }
    saved(
        scope,
        order_lifecycle::update(tx, scope, company_id, order_id, &changes).await,
        |order| order_record(&order),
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
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let order = from_request(input);
    let prepared = if let Some(tx) = client.transaction() {
        order_lifecycle::prepare_from_request(tx, scope, company_id, request_id, &order).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        order_lifecycle::prepare_from_request(sql, scope, company_id, request_id, &order).await
    }
    .map_err(db)?;
    let prepared = sql_refusal(scope, prepared)?;
    preview_order_lines(
        client,
        scope,
        &mut reviewed,
        &prepared.lines,
        &prepared.currency_code,
    )
    .await?;
    let pricing = orders::pricing_revision(&prepared.lines);
    check_pricing(input, &pricing)?;
    reviewed["pricing_revision"] = json!(pricing);
    reviewed["deliver_to"] = json!(prepared.header.deliver_to);
    reviewed["expected_on"] = json!(prepared.header.expected_on);
    reviewed["supplier_id"] = json!(prepared.supplier_id);
    reviewed["currency_code"] = json!(prepared.currency_code);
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
    if !super::guard::open(tx, scope, company_id, MANAGE_ORDERS)
        .await
        .map_err(db)?
    {
        return Err(archived());
    }
    if input.get("expected_pricing").is_some() {
        let prepared =
            order_lifecycle::prepare_from_request(tx.sql(), scope, company_id, request_id, &order)
                .await
                .map_err(db)?;
        check_pricing(
            input,
            &orders::pricing_revision(&sql_refusal(scope, prepared)?.lines),
        )?;
    }
    saved(
        scope,
        order_lifecycle::create_from_request(tx, scope, company_id, request_id, &order).await,
        |order| order_record(&order),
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
    let mut reviewed = preview_transition(
        client,
        scope,
        input,
        MANAGE_ORDERS,
        "Confirm purchase order",
    )
    .await?;
    let company = id(input, "company_id")?;
    let order = current_order(client, scope, company, id(input, "order_id")?)
        .await
        .map_err(|error| match error {
            bilibi_agent_api::Error::NotFound => {
                super::support::refusal(scope, crate::Refusal::OrderNotFound)
            }
            other => other,
        })?;
    let tx = client
        .transaction()
        .ok_or_else(|| db(bilibi_database::Error::Internal))?;
    let checked = order_lifecycle::check_submit(tx, scope.tenant(), company, &order)
        .await
        .map_err(db)?;
    sql_refusal(scope, checked)?;
    let submit_review = crate::order_approval::review_submit(tx, scope, company, &order)
        .await
        .map_err(db)?;
    if let Some(given) = input.get("expected").and_then(Value::as_str) {
        if given != submit_review.expected {
            return Err(super::support::refusal(scope, crate::Refusal::RuleChanged));
        }
    }
    reviewed["expected"] = json!(submit_review.expected);
    reviewed["requires_approval"] = json!(submit_review.requires_approval);
    reviewed["notify_confirmers"] = json!(submit_review.ask);
    reviewed["total"] = json!(submit_review.total);
    reviewed["currency_code"] = json!(submit_review.currency_code);
    Ok(reviewed)
}

async fn commit_submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let expected = input
        .get("expected")
        .and_then(Value::as_str)
        .ok_or_else(|| super::support::refusal(scope, crate::Refusal::RuleChanged))?;
    order_write!(
        tx,
        scope,
        company_id,
        order_id,
        MANAGE_ORDERS,
        order_lifecycle::submit(tx, scope, company_id, order_id, Some(expected))
    )
}

async fn current_order(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    order: i64,
) -> Result<Order> {
    if let Some(tx) = client.transaction() {
        orders::get(tx, scope, company, order).await
    } else {
        orders::get(
            client.sql_client().await.map_err(db)?,
            scope,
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
    check: impl FnOnce(&Order) -> std::result::Result<(), crate::Refusal>,
) -> Result<Value> {
    let mut reviewed = preview_transition(client, scope, input, capability, summary).await?;
    let company = id(input, "company_id")?;
    let order = id(input, "order_id")?;
    let current = current_order(client, scope, company, order).await?;
    check_revision(input, &revision(&current))?;
    sql_refusal(scope, check(&current))?;
    reviewed["record"] = order_record(&current);
    Ok(reviewed)
}

async fn preview_send(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    let mut reviewed = preview_transition(
        client,
        scope,
        input,
        MANAGE_ORDERS,
        "Mark purchase order as sent without emailing",
    )
    .await?;
    let company = id(input, "company_id")?;
    let current = current_order(client, scope, company, id(input, "order_id")?).await?;
    check_revision(input, &revision(&current))?;
    let checked = crate::order_email::check_manual_send(client, scope.tenant(), &current)
        .await
        .map_err(db)?;
    sql_refusal(scope, checked)?;
    reviewed["record"] = order_record(&current);
    Ok(reviewed)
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
        order_lifecycle::send(tx, scope, company_id, order_id, false),
        input
    )
}

async fn preview_close(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let reason = bilibi_agent_api::text_field(input, "reason");
    preview_decision(
        client,
        scope,
        input,
        MANAGE_ORDERS,
        "Close purchase order",
        |order| order_lifecycle::check_close(order, &reason).map(|_| ()),
    )
    .await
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
    let mut reviewed = preview_transition(
        client,
        scope,
        input,
        crate::CANCEL_ORDERS,
        "Cancel purchase order",
    )
    .await?;
    let company = id(input, "company_id")?;
    let current = current_order(client, scope, company, id(input, "order_id")?).await?;
    check_revision(input, &revision(&current))?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    let checked = order_lifecycle::check_cancel(client, scope, company, &current, &reason)
        .await
        .map_err(db)?;
    sql_refusal(scope, checked)?;
    reviewed["record"] = order_record(&current);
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
        crate::CANCEL_ORDERS,
        order_lifecycle::cancel(tx, scope, company_id, order_id, &reason),
        input
    )
}

agent_handler!(OrderCreate, preview_create, commit_create);
agent_handler!(OrderUpdate, preview_update, commit_update);
agent_handler!(
    OrderFromRequestOp,
    preview_from_request,
    commit_from_request
);
agent_handler!(OrderSubmit, preview_submit, commit_submit);
agent_handler!(OrderSend, preview_send, commit_send);
agent_handler!(OrderClose, preview_close, commit_close);
agent_handler!(OrderCancel, preview_cancel, commit_cancel);

pub(crate) static ORDER_CREATE: OrderCreate = OrderCreate;
pub(crate) static ORDER_UPDATE: OrderUpdate = OrderUpdate;
pub(crate) static ORDER_FROM_REQUEST: OrderFromRequestOp = OrderFromRequestOp;
pub(crate) static ORDER_SUBMIT: OrderSubmit = OrderSubmit;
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
        "requested_on":{"type":"string","maxLength":10,"description":"Requested delivery date (YYYY-MM-DD)."},
        "confirmed_on":{"type":"string","maxLength":10,"description":"Supplier's confirmed delivery date (YYYY-MM-DD)."},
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
        "deliver_to":{"type":"string","maxLength":500,"description":"Delivery address shown to the supplier."},
        "expected_on": text_prop(),
        "expected_pricing":{"type":"string","description":"Optional pricing_revision from a prior preview; when supplied, commit refuses if tax rates or agreement prices changed."},
        "custom_fields":{"type":"object","additionalProperties":true,"x-bilibi-literal-json":true,"description":"Patch of tenant-defined values for record type purchase_order. Omit or send an empty object to store nothing."},
        "lines":{"type":"array","items": line_schema()},
        "charges":{"type":"array","items": charge_schema()}
    }})
}

pub(crate) fn update_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id","expected_revision"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1},
        "expected_revision":{"type":"string","description":"The revision from the list row or order detail being edited."},
        "expected_pricing":{"type":"string","description":"Optional pricing_revision from a prior preview; when supplied with lines, commit refuses if tax rates or agreement prices changed."},
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop(),
        "reference":{"type":"string","description":"Omit to keep; blank clears."},
        "notes":{"type":"string","description":"Omit to keep; blank clears."},
        "deliver_to":{"type":"string","maxLength":500,"description":"Delivery address shown to the supplier. Blank clears it."},
        "expected_on":{"type":"string","description":"YYYY-MM-DD; omit to keep, blank clears."},
        "custom_fields":{"type":"object","additionalProperties":true,"x-bilibi-literal-json":true,"description":"Patch of tenant-defined values for record type purchase_order. Omit or send an empty object to keep stored values."},
        "lines":{"type":"array","items": line_schema(),"description":"Complete replacement lines for the draft. Omit to keep current lines."},
        "charges":{"type":"array","items": charge_schema(),"description":"Complete replacement expected charges for the draft. Omit to keep current charges."}
    }})
}

pub(crate) fn from_request_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id","currency_code"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "currency_code": text_prop(),
        "deliver_to":{"type":"string","maxLength":500,"description":"Delivery address shown to the supplier."},
        "expected_on": text_prop(),
        "expected_pricing":{"type":"string","description":"Copy pricing_revision from preview to require the same prices."}
    }})
}

pub(crate) fn id_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn submit_schema() -> Value {
    let mut schema = id_schema();
    schema["properties"]["expected"] = json!({
        "type":"string",
        "maxLength":64,
        "description":"Copy expected from the preview to confirm or submit the order."
    });
    schema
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
