//! Read operations and JSON serialization for picking lists, packing lists and confirmed sales orders.
use super::service;
use super::support::{db, id};
use crate::{
    packing_records, picking_ops, picking_records, ConfirmedSalesOrder, PackingList,
    PackingListQuery, PackingPackage, PackingStatus, PickingAllocation, PickingList,
    PickingListLine, PickingListQuery, PickingStatus, SalesOrderQuery, DEFAULT_LIMIT, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const PICKING_LISTS: &str = "supply_chain.warehouse.picking_list.list";
pub(crate) const PICKING_LIST: &str = "supply_chain.warehouse.picking_list.get";
pub(crate) const PACKING_LISTS: &str = "supply_chain.warehouse.packing_list.list";
pub(crate) const PACKING_LIST: &str = "supply_chain.warehouse.packing_list.get";
pub(crate) const SALES_ORDERS: &str = "supply_chain.warehouse.sales_order.list";
pub(crate) const PICKING_LOCATION: &str = "supply_chain.warehouse.picking_location.get";

pub(crate) struct PickingListList;
pub(crate) struct PickingListRead;
pub(crate) struct PackingListList;
pub(crate) struct PackingListRead;
pub(crate) struct SalesOrderList;
pub(crate) struct PickingLocationRead;

pub(crate) static PICKING_LIST_LIST: PickingListList = PickingListList;
pub(crate) static PICKING_LIST_READ: PickingListRead = PickingListRead;
pub(crate) static PACKING_LIST_LIST: PackingListList = PackingListList;
pub(crate) static PACKING_LIST_READ: PackingListRead = PackingListRead;
pub(crate) static SALES_ORDER_LIST: SalesOrderList = SalesOrderList;
pub(crate) static PICKING_LOCATION_READ: PickingLocationRead = PickingLocationRead;

pub(super) fn picking_line_json(line: &PickingListLine) -> Value {
    json!({
        "id": line.id,
        "line_number": line.line_number,
        "source_order_line_number": line.source_order_line_number,
        "product_id": line.product_id,
        "item_ref": line.item_ref,
        "description": line.description,
        "unit": line.unit,
        "bin_code": line.bin_code,
        "pick_sequence": line.pick_sequence,
        "requested_quantity": line.requested_quantity.to_string(),
        "picked_quantity": line.picked_quantity.to_string(),
        "short_quantity": line.short_quantity.to_string(),
        "short_reason": line.short_reason,
        "remaining_quantity": line.remaining_quantity().to_string(),
    })
}

pub(super) fn allocation_json(alloc: &PickingAllocation) -> Value {
    json!({
        "id": alloc.id,
        "picking_list_line_id": alloc.picking_list_line_id,
        "order_line_number": alloc.order_line_number,
        "pick_number": alloc.pick_number,
        "line_number": alloc.line_number,
        "item_ref": alloc.item_ref,
        "description": alloc.description,
        "unit": alloc.unit,
        "lot_code": alloc.lot_code,
        "picked_quantity": alloc.picked_quantity.to_string(),
        "packed_quantity": alloc.packed_quantity.to_string(),
        "unpacked_quantity": alloc.unpacked_quantity().to_string(),
        "picked_by_user_id": alloc.picked_by_user_id,
        "picked_at": alloc.picked_at,
    })
}

pub(super) fn picking_summary_json(list: &PickingList) -> Value {
    json!({
        "id": list.id,
        "company_id": list.company_id,
        "picking_number": list.picking_number,
        "label": format!("PKL-{}", list.picking_number),
        "status": list.status.as_str(),
        "warehouse_location_code": list.warehouse_location_code,
        "sales_order_id": list.sales_order_id,
        "sales_order_number": list.sales_order_number,
        "customer_code": list.customer_code,
        "reference": list.reference,
        "notes": list.notes,
        "revision": list.revision,
        "lines": list.lines.iter().map(picking_line_json).collect::<Vec<_>>(),
    })
}

pub(super) fn picking_detail_json(list: &PickingList) -> Value {
    json!({
        "id": list.id,
        "company_id": list.company_id,
        "picking_number": list.picking_number,
        "label": format!("PKL-{}", list.picking_number),
        "status": list.status.as_str(),
        "warehouse_location_code": list.warehouse_location_code,
        "sales_order_id": list.sales_order_id,
        "sales_order_number": list.sales_order_number,
        "customer_kind": list.customer_kind,
        "customer_id": list.customer_id,
        "customer_code": list.customer_code,
        "reference": list.reference,
        "notes": list.notes,
        "cancel_reason": list.cancel_reason,
        "revision": list.revision,
        "lines": list.lines.iter().map(picking_line_json).collect::<Vec<_>>(),
        "allocations": list.allocations.iter().map(allocation_json).collect::<Vec<_>>(),
        "events": list.events.iter().map(|e| json!({
            "id": e.id,
            "from_status": e.from_status.map(PickingStatus::as_str),
            "to_status": e.to_status.as_str(),
            "actor_user_id": e.actor_user_id,
            "reason": e.reason,
            "occurred_at": e.occurred_at,
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn package_json(pkg: &PackingPackage) -> Value {
    json!({
        "id": pkg.id,
        "package_number": pkg.package_number,
        "package_type": pkg.package_type,
        "gross_weight": pkg.gross_weight.map(|d| d.to_string()),
        "net_weight": pkg.net_weight.map(|d| d.to_string()),
        "weight_unit": pkg.weight_unit,
        "length": pkg.length.map(|d| d.to_string()),
        "width": pkg.width.map(|d| d.to_string()),
        "height": pkg.height.map(|d| d.to_string()),
        "dimension_unit": pkg.dimension_unit,
        "notes": pkg.notes,
        "lines": pkg.lines.iter().map(|l| json!({
            "id": l.id,
            "line_number": l.line_number,
            "picking_list_line_id": l.picking_list_line_id,
            "picking_allocation_id": l.picking_allocation_id,
            "source_order_line_number": l.source_order_line_number,
            "product_id": l.product_id,
            "item_ref": l.item_ref,
            "description": l.description,
            "unit": l.unit,
            "lot_code": l.lot_code,
            "quantity": l.quantity.to_string(),
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn packing_summary_json(list: &PackingList) -> Value {
    json!({
        "id": list.id,
        "company_id": list.company_id,
        "packing_number": list.packing_number,
        "label": format!("PKG-{}", list.packing_number),
        "picking_list_id": list.picking_list_id,
        "picking_number": list.picking_number,
        "status": list.status.as_str(),
        "warehouse_location_code": list.warehouse_location_code,
        "sales_order_id": list.sales_order_id,
        "sales_order_number": list.sales_order_number,
        "customer_code": list.customer_code,
        "ship_to": list.ship_to,
        "reference": list.reference,
        "notes": list.notes,
        "revision": list.revision,
        "package_count": list.packages.len(),
        "packages": list.packages.iter().map(package_json).collect::<Vec<_>>(),
    })
}

pub(super) fn packing_detail_json(list: &PackingList) -> Value {
    json!({
        "id": list.id,
        "company_id": list.company_id,
        "packing_number": list.packing_number,
        "label": format!("PKG-{}", list.packing_number),
        "picking_list_id": list.picking_list_id,
        "picking_number": list.picking_number,
        "status": list.status.as_str(),
        "warehouse_location_code": list.warehouse_location_code,
        "sales_order_id": list.sales_order_id,
        "sales_order_number": list.sales_order_number,
        "customer_kind": list.customer_kind,
        "customer_id": list.customer_id,
        "customer_code": list.customer_code,
        "ship_to": list.ship_to,
        "reference": list.reference,
        "notes": list.notes,
        "cancel_reason": list.cancel_reason,
        "revision": list.revision,
        "packages": list.packages.iter().map(package_json).collect::<Vec<_>>(),
        "events": list.events.iter().map(|e| json!({
            "id": e.id,
            "from_status": e.from_status.map(PackingStatus::as_str),
            "to_status": e.to_status.as_str(),
            "actor_user_id": e.actor_user_id,
            "reason": e.reason,
            "occurred_at": e.occurred_at,
        })).collect::<Vec<_>>(),
    })
}

fn sales_order_json(order: &ConfirmedSalesOrder) -> Value {
    json!({
        "id": order.id,
        "company_id": order.company_id,
        "sales_order_id": order.sales_order_id,
        "sales_order_number": order.sales_order_number,
        "sales_order_revision": order.sales_order_revision,
        "status": order.status,
        "customer_kind": order.customer_kind,
        "customer_id": order.customer_id,
        "customer_code": order.customer_code,
        "part_count": order.part_count,
        "parts_received": order.parts_received,
        "lines": order.lines.iter().map(|l| json!({
            "line_number": l.line_number,
            "product_id": l.product_id,
            "item_ref": l.item_ref,
            "description": l.description,
            "unit": l.unit,
            "ordered_quantity": l.ordered_quantity.to_string(),
            "allocated_quantity": l.allocated_quantity.to_string(),
            "open_quantity": l.open_quantity().to_string(),
        })).collect::<Vec<_>>(),
    })
}

fn parse_limit(input: &Value) -> bilibi_agent_api::Result<i64> {
    let limit = input
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_LIMIT);
    if !(1..=crate::MAX_LIMIT).contains(&limit) {
        return Err(bilibi_agent_api::invalid(
            "limit",
            "must be between 1 and 500",
        ));
    }
    Ok(limit)
}

impl ReadHandler for PickingListList {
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
            let company = id(input, "company_id")?;
            let status = match input
                .get("status")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "all")
            {
                None => None,
                Some(raw) => Some(PickingStatus::parse(raw).ok_or_else(|| {
                    bilibi_agent_api::invalid("status", "is not a picking status")
                })?),
            };
            let limit = parse_limit(input)?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let query = PickingListQuery { status, limit };
            let rows = if let Some(tx) = client.transaction() {
                picking_records::list_in(tx, scope.tenant(), &[company], query)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                picking_records::list_in(conn, scope.tenant(), &[company], query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({
                "picking_lists": rows.iter().map(picking_summary_json).collect::<Vec<_>>()
            })
            .into())
        })
    }
}

impl ReadHandler for PickingListRead {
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
            let company = id(input, "company_id")?;
            let picking_id = id(input, "id")?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let list = if let Some(tx) = client.transaction() {
                picking_records::get(tx, scope.tenant(), company, picking_id, true)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                picking_records::get(conn, scope.tenant(), company, picking_id, true)
                    .await
                    .map_err(db)?
            }
            .ok_or(bilibi_agent_api::Error::NotFound)?;
            Ok(picking_detail_json(&list).into())
        })
    }
}

impl ReadHandler for PackingListList {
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
            let company = id(input, "company_id")?;
            let status = match input
                .get("status")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "all")
            {
                None => None,
                Some(raw) => Some(PackingStatus::parse(raw).ok_or_else(|| {
                    bilibi_agent_api::invalid("status", "is not a packing status")
                })?),
            };
            let picking_list_id = input
                .get("picking_list_id")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0);
            let limit = parse_limit(input)?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let query = PackingListQuery {
                status,
                picking_list_id,
                limit,
            };
            let rows = if let Some(tx) = client.transaction() {
                packing_records::list_in(tx, scope.tenant(), &[company], query)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                packing_records::list_in(conn, scope.tenant(), &[company], query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({
                "packing_lists": rows.iter().map(packing_summary_json).collect::<Vec<_>>()
            })
            .into())
        })
    }
}

impl ReadHandler for PackingListRead {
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
            let company = id(input, "company_id")?;
            let packing_id = id(input, "id")?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let list = if let Some(tx) = client.transaction() {
                packing_records::get(tx, scope.tenant(), company, packing_id, true)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                packing_records::get(conn, scope.tenant(), company, packing_id, true)
                    .await
                    .map_err(db)?
            }
            .ok_or(bilibi_agent_api::Error::NotFound)?;
            Ok(packing_detail_json(&list).into())
        })
    }
}

impl ReadHandler for SalesOrderList {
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
            let company = id(input, "company_id")?;
            let open_only = input
                .get("open_only")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let limit = parse_limit(input)?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let query = SalesOrderQuery { open_only, limit };
            let rows = if let Some(tx) = client.transaction() {
                picking_records::list_sales_orders_in(tx, scope.tenant(), &[company], query)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                picking_records::list_sales_orders_in(conn, scope.tenant(), &[company], query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({
                "sales_orders": rows.iter().map(sales_order_json).collect::<Vec<_>>()
            })
            .into())
        })
    }
}

impl ReadHandler for PickingLocationRead {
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
            let company = id(input, "company_id")?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let warehouse = service()?;
            let code = if let Some(tx) = client.transaction() {
                picking_ops::read_default_picking_location(tx, warehouse, scope, company)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                picking_ops::read_default_picking_location(conn, warehouse, scope, company)
                    .await
                    .map_err(db)?
            };
            Ok(json!({
                "company_id": company,
                "default_picking_location_code": code,
            })
            .into())
        })
    }
}

pub(super) fn picking_list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "status": {"type": "string", "enum": ["draft", "in_progress", "picked", "packed", "cancelled"]},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500}
        }
    })
}

pub(super) fn record_get_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1}
        }
    })
}

pub(super) fn packing_list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "status": {"type": "string", "enum": ["draft", "packed", "cancelled"]},
            "picking_list_id": {"type": "integer", "minimum": 1},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500}
        }
    })
}

pub(super) fn sales_order_list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "open_only": {"type": "boolean"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500}
        }
    })
}

pub(super) fn company_only_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1}
        }
    })
}
