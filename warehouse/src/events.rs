//! Version 1 domain event publication for Supply Chain Warehouse.
use crate::{PackingList, TransferOrder, TransferReceipt, TransferShipment, Warehouse};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_events::NewEvent;
use rust_decimal::Decimal;
use serde_json::json;

pub const SHIPMENT_SHIPPED: &str = "supply_chain/warehouse.shipment_shipped";
pub const RECEIPT_RECEIVED: &str = "supply_chain/warehouse.receipt_received";
pub const ORDER_CLOSED: &str = "supply_chain/warehouse.order_closed";
pub const PACKING_COMPLETED: &str = "supply_chain/warehouse.packing_completed";

pub(crate) async fn publish_shipment(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    order: &TransferOrder,
    shipment: &TransferShipment,
) -> Result<()> {
    let row = tx
        .sql()
        .query_one(
            "SELECT to_char(shipped_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM supply_chain_warehouse_transfer_shipments \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tx.context().tenant, &order.company_id, &shipment.id],
        )
        .await?;
    let shipped_at: String = row.try_get(0)?;
    let subject = format!("transfer_order:{}", order.id);
    let part_count = shipment.lines.len();
    for line in &shipment.lines {
        let key = format!("shipment:{}:line:{}", shipment.id, line.line_number);
        service
            .events
            .record(
                tx,
                NewEvent {
                    name: SHIPMENT_SHIPPED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": order.company_id,
                        "transfer_order_id": order.id,
                        "transfer_number": order.transfer_number,
                        "shipment_id": shipment.id,
                        "shipment_number": shipment.shipment_number,
                        "shipped_on": shipment.shipped_on,
                        "shipped_at": shipped_at,
                        "source_location_code": shipment.source_location_code,
                        "in_transit_location_code": shipment.in_transit_location_code,
                        "destination_location_code": order.destination_location_code,
                        "carrier_reference": shipment.carrier_reference,
                        "notes": shipment.notes,
                        "part_index": line.line_number,
                        "part_count": part_count,
                        "line": {
                            "id": line.id,
                            "line_number": line.line_number,
                            "transfer_order_line_id": line.transfer_order_line_id,
                            "order_line_number": line.order_line_number,
                            "item_ref": line.item_ref,
                            "description": line.description,
                            "unit": line.unit,
                            "lot_code": line.lot_code,
                            "quantity": line.shipped_quantity.to_string(),
                        }
                    }),
                },
            )
            .await?;
    }
    Ok(())
}

pub(crate) async fn publish_receipt(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    order: &TransferOrder,
    receipt: &TransferReceipt,
) -> Result<()> {
    let row = tx
        .sql()
        .query_one(
            "SELECT to_char(received_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM supply_chain_warehouse_transfer_receipts \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tx.context().tenant, &order.company_id, &receipt.id],
        )
        .await?;
    let received_at: String = row.try_get(0)?;
    let subject = format!("transfer_order:{}", order.id);
    let part_count = receipt.lines.len();
    for line in &receipt.lines {
        let key = format!("receipt:{}:line:{}", receipt.id, line.line_number);
        service
            .events
            .record(
                tx,
                NewEvent {
                    name: RECEIPT_RECEIVED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": order.company_id,
                        "transfer_order_id": order.id,
                        "transfer_number": order.transfer_number,
                        "receipt_id": receipt.id,
                        "receipt_number": receipt.receipt_number,
                        "received_on": receipt.received_on,
                        "received_at": received_at,
                        "source_location_code": order.source_location_code,
                        "in_transit_location_code": receipt.in_transit_location_code,
                        "destination_location_code": receipt.destination_location_code,
                        "notes": receipt.notes,
                        "part_index": line.line_number,
                        "part_count": part_count,
                        "line": {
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
                            "quantity": line.received_quantity.to_string(),
                        }
                    }),
                },
            )
            .await?;
    }
    Ok(())
}

pub(crate) async fn publish_close(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    order: &TransferOrder,
) -> Result<()> {
    let row = tx
        .sql()
        .query_one(
            "SELECT to_char(closed_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM supply_chain_warehouse_transfer_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tx.context().tenant, &order.company_id, &order.id],
        )
        .await?;
    let closed_at: Option<String> = row.try_get(0)?;
    let closed_at = closed_at.ok_or(Error::Internal)?;
    let in_transit_location_code = order
        .in_transit_location_code
        .as_deref()
        .ok_or(Error::Internal)?;
    let reason = order.close_reason.as_deref().ok_or(Error::Internal)?;
    let mut variances = Vec::new();
    for shipment in &order.shipments {
        for sline in &shipment.lines {
            if sline.transit_variance_quantity > Decimal::ZERO {
                variances.push((shipment.id, shipment.shipment_number, sline));
            }
        }
    }
    let subject = format!("transfer_order:{}", order.id);
    if variances.is_empty() {
        let key = format!("close:{}:part:1", order.id);
        service
            .events
            .record(
                tx,
                NewEvent {
                    name: ORDER_CLOSED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": order.company_id,
                        "transfer_order_id": order.id,
                        "transfer_number": order.transfer_number,
                        "closed_at": closed_at,
                        "reason": reason,
                        "source_location_code": order.source_location_code,
                        "in_transit_location_code": in_transit_location_code,
                        "destination_location_code": order.destination_location_code,
                        "part_index": 1,
                        "part_count": 1,
                        "variance_line": serde_json::Value::Null,
                    }),
                },
            )
            .await?;
        return Ok(());
    }
    let part_count = variances.len();
    for (idx, (shipment_id, shipment_number, sline)) in variances.into_iter().enumerate() {
        let part_index = idx + 1;
        let key = format!("close:{}:part:{part_index}", order.id);
        service
            .events
            .record(
                tx,
                NewEvent {
                    name: ORDER_CLOSED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": order.company_id,
                        "transfer_order_id": order.id,
                        "transfer_number": order.transfer_number,
                        "closed_at": closed_at,
                        "reason": reason,
                        "source_location_code": order.source_location_code,
                        "in_transit_location_code": in_transit_location_code,
                        "destination_location_code": order.destination_location_code,
                        "part_index": part_index,
                        "part_count": part_count,
                        "variance_line": {
                            "shipment_id": shipment_id,
                            "shipment_number": shipment_number,
                            "shipment_line_id": sline.id,
                            "transfer_order_line_id": sline.transfer_order_line_id,
                            "order_line_number": sline.order_line_number,
                            "item_ref": sline.item_ref,
                            "description": sline.description,
                            "unit": sline.unit,
                            "lot_code": sline.lot_code,
                            "variance_quantity": sline.transit_variance_quantity.to_string(),
                        }
                    }),
                },
            )
            .await?;
    }
    Ok(())
}

pub(crate) async fn publish_packing_completed(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    packing: &PackingList,
) -> Result<()> {
    let row = tx
        .sql()
        .query_one(
            "SELECT to_char(packed_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM supply_chain_warehouse_packing_lists \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tx.context().tenant, &packing.company_id, &packing.id],
        )
        .await?;
    let packed_at: Option<String> = row.try_get(0)?;
    let packed_at = packed_at.ok_or(Error::Internal)?;

    let mut entries = Vec::new();
    for pkg in &packing.packages {
        for line in &pkg.lines {
            entries.push((pkg, line));
        }
    }
    let part_count = entries.len();
    let package_count = packing.packages.len();
    let subject = format!("packing_list:{}", packing.id);

    for (idx, (pkg, line)) in entries.into_iter().enumerate() {
        let part_index = idx + 1;
        let key = format!("packing_list:{}:line:{part_index}", packing.id);
        service
            .events
            .record(
                tx,
                NewEvent {
                    name: PACKING_COMPLETED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": packing.company_id,
                        "packing_list_id": packing.id,
                        "packing_number": packing.packing_number,
                        "picking_list_id": packing.picking_list_id,
                        "picking_number": packing.picking_number,
                        "warehouse_location_code": packing.warehouse_location_code,
                        "sales_order_id": packing.sales_order_id,
                        "sales_order_number": packing.sales_order_number,
                        "customer_kind": packing.customer_kind,
                        "customer_id": packing.customer_id,
                        "customer_code": packing.customer_code,
                        "ship_to": packing.ship_to,
                        "reference": packing.reference,
                        "notes": packing.notes,
                        "matched_delivery_id": packing.matched_delivery_id,
                        "matched_delivery_number": packing.matched_delivery_number,
                        "packed_at": packed_at,
                        "package_count": package_count,
                        "part_index": part_index,
                        "part_count": part_count,
                        "package": {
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
                        },
                        "line": {
                            "id": line.id,
                            "line_number": line.line_number,
                            "picking_list_line_id": line.picking_list_line_id,
                            "picking_allocation_id": line.picking_allocation_id,
                            "source_order_line_number": line.source_order_line_number,
                            "product_id": line.product_id,
                            "item_ref": line.item_ref,
                            "description": line.description,
                            "unit": line.unit,
                            "lot_code": line.lot_code,
                            "quantity": line.quantity.to_string(),
                        }
                    }),
                },
            )
            .await?;
    }
    Ok(())
}
