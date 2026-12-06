//! Read operations and JSON serialization for SupplyChain.Warehouse.
use super::service;
use super::support::{db, id};
use crate::{
    lifecycle, records, InTransitLot, InTransitQuery, TransferOrder, TransferOrderLine,
    TransferOrderQuery, TransferReceipt, TransferShipment, TransferStatus, DEFAULT_LIMIT, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const ORDERS: &str = "supply_chain.warehouse.transfer_order.list";
pub(crate) const ORDER: &str = "supply_chain.warehouse.transfer_order.get";
pub(crate) const IN_TRANSIT: &str = "supply_chain.warehouse.in_transit.list";
pub(crate) const SETTINGS: &str = "supply_chain.warehouse.in_transit_location.get";

pub(crate) struct OrderList;
pub(crate) struct OrderRead;
pub(crate) struct InTransitList;
pub(crate) struct SettingsRead;

pub(crate) static ORDER_LIST: OrderList = OrderList;
pub(crate) static ORDER_READ: OrderRead = OrderRead;
pub(crate) static IN_TRANSIT_LIST: InTransitList = InTransitList;
pub(crate) static SETTINGS_READ: SettingsRead = SettingsRead;

pub(super) fn order_line_json(line: &TransferOrderLine) -> Value {
    json!({
        "id": line.id,
        "line_number": line.line_number,
        "item_ref": line.item_ref,
        "description": line.description,
        "unit": line.unit,
        "ordered_quantity": line.ordered_quantity.to_string(),
        "shipped_quantity": line.shipped_quantity.to_string(),
        "received_quantity": line.received_quantity.to_string(),
        "transit_variance_quantity": line.transit_variance_quantity.to_string(),
        "unshipped_quantity": line.unshipped_quantity().to_string(),
        "in_transit_quantity": line.in_transit_quantity().to_string(),
    })
}

pub(super) fn shipment_json(shipment: &TransferShipment) -> Value {
    json!({
        "id": shipment.id,
        "shipment_number": shipment.shipment_number,
        "shipped_on": shipment.shipped_on,
        "source_location_code": shipment.source_location_code,
        "in_transit_location_code": shipment.in_transit_location_code,
        "carrier_reference": shipment.carrier_reference,
        "notes": shipment.notes,
        "shipped_by_user_id": shipment.shipped_by_user_id,
        "shipped_at": shipment.shipped_at,
        "lines": shipment.lines.iter().map(|line| json!({
            "id": line.id,
            "line_number": line.line_number,
            "transfer_order_line_id": line.transfer_order_line_id,
            "order_line_number": line.order_line_number,
            "item_ref": line.item_ref,
            "description": line.description,
            "unit": line.unit,
            "lot_code": line.lot_code,
            "shipped_quantity": line.shipped_quantity.to_string(),
            "received_quantity": line.received_quantity.to_string(),
            "transit_variance_quantity": line.transit_variance_quantity.to_string(),
            "in_transit_quantity": line.in_transit_quantity().to_string(),
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn receipt_json(receipt: &TransferReceipt) -> Value {
    json!({
        "id": receipt.id,
        "receipt_number": receipt.receipt_number,
        "received_on": receipt.received_on,
        "in_transit_location_code": receipt.in_transit_location_code,
        "destination_location_code": receipt.destination_location_code,
        "notes": receipt.notes,
        "received_by_user_id": receipt.received_by_user_id,
        "received_at": receipt.received_at,
        "lines": receipt.lines.iter().map(|line| json!({
            "id": line.id,
            "line_number": line.line_number,
            "transfer_order_line_id": line.transfer_order_line_id,
            "order_line_number": line.order_line_number,
            "shipment_id": line.shipment_id,
            "shipment_number": line.shipment_number,
            "shipment_line_id": line.shipment_line_id,
            "item_ref": line.item_ref,
            "description": line.description,
            "unit": line.unit,
            "lot_code": line.lot_code,
            "received_quantity": line.received_quantity.to_string(),
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn order_summary_json(order: &TransferOrder) -> Value {
    json!({
        "id": order.id,
        "company_id": order.company_id,
        "transfer_number": order.transfer_number,
        "status": order.status.as_str(),
        "source_location_code": order.source_location_code,
        "destination_location_code": order.destination_location_code,
        "in_transit_location_code": order.in_transit_location_code,
        "expected_ship_on": order.expected_ship_on,
        "expected_receive_on": order.expected_receive_on,
        "reference": order.reference,
        "notes": order.notes,
        "close_reason": order.close_reason,
        "cancel_reason": order.cancel_reason,
        "revision": order.revision,
        "lines": order.lines.iter().map(order_line_json).collect::<Vec<_>>(),
    })
}

pub(super) fn order_detail_json(order: &TransferOrder) -> Value {
    let mut value = order_summary_json(order);
    value["shipments"] = json!(order
        .shipments
        .iter()
        .map(shipment_json)
        .collect::<Vec<_>>());
    value["receipts"] = json!(order.receipts.iter().map(receipt_json).collect::<Vec<_>>());
    value["events"] = json!(order
        .events
        .iter()
        .map(|event| json!({
            "id": event.id,
            "from_status": event.from_status.map(TransferStatus::as_str),
            "to_status": event.to_status.as_str(),
            "actor_user_id": event.actor_user_id,
            "actor_impersonator_id": event.actor_impersonator_id,
            "reason": event.reason,
            "occurred_at": event.occurred_at,
        }))
        .collect::<Vec<_>>());
    value
}

fn in_transit_json(row: &InTransitLot) -> Value {
    json!({
        "company_id": row.company_id,
        "transfer_order_id": row.transfer_order_id,
        "transfer_number": row.transfer_number,
        "order_status": row.order_status.as_str(),
        "shipment_id": row.shipment_id,
        "shipment_number": row.shipment_number,
        "shipment_line_id": row.shipment_line_id,
        "transfer_order_line_id": row.transfer_order_line_id,
        "order_line_number": row.order_line_number,
        "shipped_on": row.shipped_on,
        "source_location_code": row.source_location_code,
        "in_transit_location_code": row.in_transit_location_code,
        "destination_location_code": row.destination_location_code,
        "item_ref": row.item_ref,
        "description": row.description,
        "unit": row.unit,
        "lot_code": row.lot_code,
        "shipped_quantity": row.shipped_quantity.to_string(),
        "received_quantity": row.received_quantity.to_string(),
        "in_transit_quantity": row.in_transit_quantity.to_string(),
    })
}

fn status_text(input: &Value) -> bilibi_agent_api::Result<Option<&str>> {
    match input.get("status") {
        None => Ok(None),
        Some(Value::String(value)) if value == "all" => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(bilibi_agent_api::invalid("status", "is invalid")),
    }
}

impl ReadHandler for OrderList {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            let status = match status_text(input)? {
                None => None,
                Some(value) => Some(
                    TransferStatus::parse(value)
                        .ok_or_else(|| bilibi_agent_api::invalid("status", "is invalid"))?,
                ),
            };
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let query = TransferOrderQuery {
                status,
                limit: DEFAULT_LIMIT,
            };
            let rows = if let Some(tx) = client.transaction() {
                records::list_in(tx, scope.tenant(), &[company_id], query)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                records::list_in(conn, scope.tenant(), &[company_id], query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(order_summary_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for OrderRead {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            let order_id = id(input, "transfer_order_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let order = if let Some(tx) = client.transaction() {
                records::get(tx, scope.tenant(), company_id, order_id, true)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                records::get(conn, scope.tenant(), company_id, order_id, true)
                    .await
                    .map_err(db)?
            }
            .ok_or(bilibi_agent_api::Error::NotFound)?;
            Ok(json!({"record": order_detail_json(&order)}).into())
        })
    }
}

impl ReadHandler for InTransitList {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let query = InTransitQuery {
                item_ref: input
                    .get("item_ref")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                lot_code: input
                    .get("lot_code")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                limit: DEFAULT_LIMIT,
            };
            let rows = if let Some(tx) = client.transaction() {
                records::list_in_transit_in(tx, scope.tenant(), &[company_id], &query)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                records::list_in_transit_in(conn, scope.tenant(), &[company_id], &query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(in_transit_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for SettingsRead {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let warehouse = service()?;
            let code = lifecycle::read_in_transit_location(client, warehouse, scope, company_id)
                .await
                .map_err(db)?;
            Ok(
                json!({"record": {"company_id": company_id, "in_transit_location_code": code}})
                    .into(),
            )
        })
    }
}

pub(crate) fn list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "status": {
                "type": "string",
                "enum": ["all", "draft", "partially_shipped", "in_transit", "partially_received", "received", "closed", "cancelled"]
            }
        }
    })
}

pub(crate) fn order_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "transfer_order_id"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "transfer_order_id": {"type": "integer", "minimum": 1}
        }
    })
}

pub(crate) fn in_transit_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "item_ref": {"type": "string", "maxLength": 100},
            "lot_code": {"type": "string", "maxLength": 255}
        }
    })
}

pub(crate) fn settings_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1}
        }
    })
}
