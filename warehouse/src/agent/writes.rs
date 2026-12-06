//! Write operations (preview + commit) for SupplyChain.Warehouse.
use super::reads::{order_detail_json, order_summary_json};
use super::service;
use super::support::{agent_handler, company_write, db, expected_revision, id, review};
use crate::{
    fulfill, lifecycle, records, NewReceipt, NewReceiptLine, NewShipment, NewShipmentLine,
    NewTransferOrder, NewTransferOrderLine, TransferOrder, TransferOrderChanges, CONFIGURE, MANAGE,
    RECEIVE, SHIP,
};
use bilibi_agent_api::{json::Output, Error as AgentError, OperationClient, Result};
use bilibi_database::{Error as DbError, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const CONFIGURE_KEY: &str = "supply_chain.warehouse.in_transit_location.configure";
pub(crate) const CREATE: &str = "supply_chain.warehouse.transfer_order.create";
pub(crate) const UPDATE: &str = "supply_chain.warehouse.transfer_order.update";
pub(crate) const CANCEL: &str = "supply_chain.warehouse.transfer_order.cancel";
pub(crate) const SHIP_OP: &str = "supply_chain.warehouse.transfer_order.ship";
pub(crate) const RECEIVE_OP: &str = "supply_chain.warehouse.transfer_order.receive";
pub(crate) const CLOSE: &str = "supply_chain.warehouse.transfer_order.close";

fn optional_text_field(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .map(|_| bilibi_agent_api::text_field(input, key))
}

fn parse_order_lines(input: &Value) -> Vec<NewTransferOrderLine> {
    input
        .get("lines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|line| NewTransferOrderLine {
            item_ref: bilibi_agent_api::text_field(line, "item_ref"),
            description: bilibi_agent_api::text_field(line, "description"),
            unit: bilibi_agent_api::text_field(line, "unit"),
            ordered_quantity: bilibi_agent_api::text_field(line, "ordered_quantity"),
        })
        .collect()
}

fn new_order(input: &Value) -> NewTransferOrder {
    NewTransferOrder {
        source_location_code: bilibi_agent_api::text_field(input, "source_location_code"),
        destination_location_code: bilibi_agent_api::text_field(input, "destination_location_code"),
        in_transit_location_code: bilibi_agent_api::text_field(input, "in_transit_location_code"),
        expected_ship_on: optional_text_field(input, "expected_ship_on"),
        expected_receive_on: optional_text_field(input, "expected_receive_on"),
        reference: bilibi_agent_api::text_field(input, "reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        lines: parse_order_lines(input),
    }
}

fn order_changes(input: &Value) -> TransferOrderChanges {
    TransferOrderChanges {
        source_location_code: optional_text_field(input, "source_location_code"),
        destination_location_code: optional_text_field(input, "destination_location_code"),
        in_transit_location_code: optional_text_field(input, "in_transit_location_code"),
        expected_ship_on: optional_text_field(input, "expected_ship_on"),
        expected_receive_on: optional_text_field(input, "expected_receive_on"),
        reference: optional_text_field(input, "reference"),
        notes: optional_text_field(input, "notes"),
        lines: input.get("lines").map(|_| parse_order_lines(input)),
    }
}

fn new_shipment(input: &Value) -> NewShipment {
    NewShipment {
        shipped_on: optional_text_field(input, "shipped_on"),
        carrier_reference: bilibi_agent_api::text_field(input, "carrier_reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        lines: input
            .get("lines")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|line| NewShipmentLine {
                transfer_order_line_id: line["transfer_order_line_id"].as_i64().unwrap_or(0),
                lot_code: bilibi_agent_api::text_field(line, "lot_code"),
                quantity: bilibi_agent_api::text_field(line, "quantity"),
            })
            .collect(),
    }
}

fn new_receipt(input: &Value) -> NewReceipt {
    NewReceipt {
        received_on: optional_text_field(input, "received_on"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        lines: input
            .get("lines")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|line| NewReceiptLine {
                shipment_line_id: line["shipment_line_id"].as_i64().unwrap_or(0),
                quantity: bilibi_agent_api::text_field(line, "quantity"),
            })
            .collect(),
    }
}

async fn check_revision_on(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    expected: i32,
) -> Result<TransferOrder> {
    let order = records::get(sql, scope.tenant(), company_id, order_id, true)
        .await
        .map_err(db)?
        .ok_or(AgentError::NotFound)?;
    if order.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    Ok(order)
}

async fn preview_revision_record(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    capability: &str,
    summary: &str,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, capability, summary).await?;
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "transfer_order_id")?;
    let expected = expected_revision(input)?;
    let order = if let Some(tx) = client.transaction() {
        check_revision_on(tx, scope, company_id, order_id, expected).await?
    } else {
        let conn = client.sql_client().await.map_err(db)?;
        check_revision_on(conn, scope, company_id, order_id, expected).await?
    };
    reviewed["transfer_order_id"] = json!(order_id);
    reviewed["record"] = order_summary_json(&order);
    Ok(reviewed)
}

async fn commit_check_revision(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    expected: i32,
) -> bilibi_database::Result<()> {
    let row = tx
        .sql()
        .query_opt(
            "SELECT rule_revision FROM supply_chain_warehouse_transfer_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE",
            &[&scope.tenant(), &company_id, &order_id],
        )
        .await?
        .ok_or(DbError::NotFound)?;
    let actual: i32 = row.get(0);
    if actual != expected {
        return Err(DbError::Conflict);
    }
    Ok(())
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
        "Set default in-transit location",
    )
    .await?;
    reviewed["in_transit_location_code"] =
        json!(optional_text_field(input, "in_transit_location_code"));
    Ok(reviewed)
}

async fn commit_configure(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let code = optional_text_field(input, "in_transit_location_code");
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        CONFIGURE,
        lifecycle::configure_in_transit_location(warehouse, tx, scope, company_id, code.as_deref()),
        |saved| json!({"company_id": company_id, "in_transit_location_code": saved})
    )
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, MANAGE, "Create a transfer order").await?;
    reviewed["source_location_code"] =
        json!(bilibi_agent_api::text_field(input, "source_location_code"));
    reviewed["destination_location_code"] = json!(bilibi_agent_api::text_field(
        input,
        "destination_location_code"
    ));
    reviewed["in_transit_location_code"] =
        json!(optional_text_field(input, "in_transit_location_code"));
    reviewed["lines"] = json!(input.get("lines").cloned().unwrap_or(json!([])));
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
        MANAGE,
        lifecycle::create(tx, scope, company_id, &order),
        |saved| order_detail_json(&saved)
    )
}

async fn preview_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = preview_revision_record(
        client,
        scope,
        input,
        MANAGE,
        "Update a draft transfer order",
    )
    .await?;
    if let Some(lines) = input.get("lines") {
        reviewed["lines"] = lines.clone();
    }
    Ok(reviewed)
}

async fn commit_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "transfer_order_id")?;
    let expected = expected_revision(input)?;
    let changes = order_changes(input);
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, order_id, expected).await?;
            lifecycle::update(tx, scope, company_id, order_id, &changes).await
        },
        |saved| order_detail_json(&saved)
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = preview_revision_record(
        client,
        scope,
        input,
        MANAGE,
        "Cancel a draft transfer order",
    )
    .await?;
    reviewed["reason"] = json!(bilibi_agent_api::text_field(input, "reason"));
    Ok(reviewed)
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "transfer_order_id")?;
    let expected = expected_revision(input)?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, order_id, expected).await?;
            lifecycle::cancel(tx, scope, company_id, order_id, &reason).await
        },
        |saved| order_detail_json(&saved)
    )
}

async fn preview_ship(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    let mut reviewed =
        preview_revision_record(client, scope, input, SHIP, "Ship a transfer order").await?;
    reviewed["lines"] = json!(input.get("lines").cloned().unwrap_or(json!([])));
    Ok(reviewed)
}

async fn commit_ship(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "transfer_order_id")?;
    let expected = expected_revision(input)?;
    let shipment = new_shipment(input);
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        SHIP,
        async {
            commit_check_revision(tx, scope, company_id, order_id, expected).await?;
            fulfill::ship(warehouse, tx, scope, company_id, order_id, &shipment).await
        },
        |saved| order_detail_json(&saved)
    )
}

async fn preview_receive(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed =
        preview_revision_record(client, scope, input, RECEIVE, "Receive a transfer order").await?;
    reviewed["lines"] = json!(input.get("lines").cloned().unwrap_or(json!([])));
    Ok(reviewed)
}

async fn commit_receive(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "transfer_order_id")?;
    let expected = expected_revision(input)?;
    let receipt = new_receipt(input);
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        RECEIVE,
        async {
            commit_check_revision(tx, scope, company_id, order_id, expected).await?;
            fulfill::receive(warehouse, tx, scope, company_id, order_id, &receipt).await
        },
        |saved| order_detail_json(&saved)
    )
}

async fn preview_close(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = preview_revision_record(
        client,
        scope,
        input,
        MANAGE,
        "Close a transfer order and post any in-transit remainder as transit variance",
    )
    .await?;
    reviewed["reason"] = json!(bilibi_agent_api::text_field(input, "reason"));
    Ok(reviewed)
}

async fn commit_close(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "transfer_order_id")?;
    let expected = expected_revision(input)?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, order_id, expected).await?;
            lifecycle::close(warehouse, tx, scope, company_id, order_id, &reason).await
        },
        |saved| order_detail_json(&saved)
    )
}

agent_handler!(ConfigureOp, preview_configure, commit_configure);
agent_handler!(CreateOp, preview_create, commit_create);
agent_handler!(UpdateOp, preview_update, commit_update);
agent_handler!(CancelOp, preview_cancel, commit_cancel);
agent_handler!(ShipOp, preview_ship, commit_ship);
agent_handler!(ReceiveOp, preview_receive, commit_receive);
agent_handler!(CloseOp, preview_close, commit_close);

pub(crate) static CONFIGURE_OP: ConfigureOp = ConfigureOp;
pub(crate) static CREATE_OP: CreateOp = CreateOp;
pub(crate) static UPDATE_OP: UpdateOp = UpdateOp;
pub(crate) static CANCEL_OP: CancelOp = CancelOp;
pub(crate) static SHIP_HANDLER: ShipOp = ShipOp;
pub(crate) static RECEIVE_HANDLER: ReceiveOp = ReceiveOp;
pub(crate) static CLOSE_OP: CloseOp = CloseOp;
pub(crate) fn configure_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "in_transit_location_code": {"type": "string", "nullable": true, "maxLength": 64}
        }
    })
}

pub(crate) fn create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "source_location_code", "destination_location_code", "lines"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "source_location_code": {"type": "string", "maxLength": 64},
            "destination_location_code": {"type": "string", "maxLength": 64},
            "in_transit_location_code": {"type": "string", "maxLength": 64},
            "expected_ship_on": {"type": "string"},
            "expected_receive_on": {"type": "string"},
            "reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["item_ref", "unit", "ordered_quantity"],
                    "additionalProperties": false,
                    "properties": {
                        "item_ref": {"type": "string", "maxLength": 100},
                        "description": {"type": "string", "maxLength": 500},
                        "unit": {"type": "string", "maxLength": 32},
                        "ordered_quantity": {"type": "string", "maxLength": 40}
                    }
                }
            }
        }
    })
}

pub(crate) fn update_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "transfer_order_id", "expected_revision"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "transfer_order_id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "source_location_code": {"type": "string", "maxLength": 64},
            "destination_location_code": {"type": "string", "maxLength": 64},
            "in_transit_location_code": {"type": "string", "maxLength": 64},
            "expected_ship_on": {"type": "string"},
            "expected_receive_on": {"type": "string"},
            "reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["item_ref", "unit", "ordered_quantity"],
                    "additionalProperties": false,
                    "properties": {
                        "item_ref": {"type": "string", "maxLength": 100},
                        "description": {"type": "string", "maxLength": 500},
                        "unit": {"type": "string", "maxLength": 32},
                        "ordered_quantity": {"type": "string", "maxLength": 40}
                    }
                }
            }
        }
    })
}

pub(crate) fn ship_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "transfer_order_id", "expected_revision", "lines"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "transfer_order_id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "shipped_on": {"type": "string"},
            "carrier_reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["transfer_order_line_id", "quantity"],
                    "additionalProperties": false,
                    "properties": {
                        "transfer_order_line_id": {"type": "integer", "minimum": 1},
                        "lot_code": {"type": "string", "maxLength": 255},
                        "quantity": {"type": "string", "maxLength": 40}
                    }
                }
            }
        }
    })
}

pub(crate) fn receive_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "transfer_order_id", "expected_revision", "lines"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "transfer_order_id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "received_on": {"type": "string"},
            "notes": {"type": "string", "maxLength": 1000},
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["shipment_line_id", "quantity"],
                    "additionalProperties": false,
                    "properties": {
                        "shipment_line_id": {"type": "integer", "minimum": 1},
                        "quantity": {"type": "string", "maxLength": 40}
                    }
                }
            }
        }
    })
}

pub(crate) fn reason_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "transfer_order_id", "expected_revision", "reason"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "transfer_order_id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}
