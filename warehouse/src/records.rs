//! Private SQL reads, writes and audit Change builders for SupplyChain.Warehouse.
use crate::validate::ValidOrderLine;
use crate::{
    InTransitLot, InTransitQuery, TransferEvent, TransferOrder, TransferOrderLine,
    TransferOrderQuery, TransferReceipt, TransferReceiptLine, TransferShipment,
    TransferShipmentLine, TransferStatus,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

pub(crate) const HEADER: &str = "\
    o.id,o.company_id,o.transfer_number,o.status,\
    o.source_location_code,o.destination_location_code,o.in_transit_location_code,\
    to_char(o.expected_ship_on,'YYYY-MM-DD') AS expected_ship_on,\
    to_char(o.expected_receive_on,'YYYY-MM-DD') AS expected_receive_on,\
    o.reference,o.notes,o.close_reason,o.cancel_reason,\
    o.created_by_user_id,o.created_by_impersonator_id,\
    o.first_shipped_at,o.received_at,\
    o.closed_by_user_id,o.closed_by_impersonator_id,o.closed_at,\
    o.cancelled_by_user_id,o.cancelled_by_impersonator_id,o.cancelled_at,\
    o.rule_revision,o.created_at,o.updated_at";

pub(crate) const LINE_COLS: &str = "\
    id,line_number,item_ref,description,unit,\
    ordered_quantity,shipped_quantity,received_quantity,transit_variance_quantity";

pub(crate) fn change(kind: &str, id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: format!("supply_chain_warehouse_{kind}"),
        id,
        old,
        new,
    }
}

pub(crate) fn header_json(o: &TransferOrder) -> Value {
    json!({
        "id": o.id,
        "company_id": o.company_id,
        "transfer_number": o.transfer_number,
        "status": o.status.as_str(),
        "source_location_code": o.source_location_code,
        "destination_location_code": o.destination_location_code,
        "in_transit_location_code": o.in_transit_location_code,
        "expected_ship_on": o.expected_ship_on,
        "expected_receive_on": o.expected_receive_on,
        "reference": o.reference,
        "notes": o.notes,
        "close_reason": o.close_reason,
        "cancel_reason": o.cancel_reason,
        "rule_revision": o.revision,
    })
}

pub(crate) fn order_line_json(order_id: i64, l: &TransferOrderLine) -> Value {
    json!({
        "id": l.id,
        "transfer_order_id": order_id,
        "line_number": l.line_number,
        "item_ref": l.item_ref,
        "description": l.description,
        "unit": l.unit,
        "ordered_quantity": l.ordered_quantity.to_string(),
        "shipped_quantity": l.shipped_quantity.to_string(),
        "received_quantity": l.received_quantity.to_string(),
        "transit_variance_quantity": l.transit_variance_quantity.to_string(),
    })
}

pub(crate) fn header(row: &Row) -> Result<TransferOrder> {
    let status = TransferStatus::parse(row.try_get("status")?).ok_or(Error::Internal)?;
    Ok(TransferOrder {
        id: row.try_get("id")?,
        company_id: row.try_get("company_id")?,
        transfer_number: row.try_get("transfer_number")?,
        status,
        source_location_code: row.try_get("source_location_code")?,
        destination_location_code: row.try_get("destination_location_code")?,
        in_transit_location_code: row.try_get("in_transit_location_code")?,
        expected_ship_on: row.try_get("expected_ship_on")?,
        expected_receive_on: row.try_get("expected_receive_on")?,
        reference: row.try_get("reference")?,
        notes: row.try_get("notes")?,
        close_reason: row.try_get("close_reason")?,
        cancel_reason: row.try_get("cancel_reason")?,
        created_by_user_id: row.try_get("created_by_user_id")?,
        created_by_impersonator_id: row.try_get("created_by_impersonator_id")?,
        first_shipped_at: row.try_get("first_shipped_at")?,
        received_at: row.try_get("received_at")?,
        closed_by_user_id: row.try_get("closed_by_user_id")?,
        closed_by_impersonator_id: row.try_get("closed_by_impersonator_id")?,
        closed_at: row.try_get("closed_at")?,
        cancelled_by_user_id: row.try_get("cancelled_by_user_id")?,
        cancelled_by_impersonator_id: row.try_get("cancelled_by_impersonator_id")?,
        cancelled_at: row.try_get("cancelled_at")?,
        revision: row.try_get("rule_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        lines: Vec::new(),
        shipments: Vec::new(),
        receipts: Vec::new(),
        events: Vec::new(),
    })
}

fn read_order_line(row: &Row) -> Result<TransferOrderLine> {
    Ok(TransferOrderLine {
        id: row.try_get("id")?,
        line_number: row.try_get("line_number")?,
        item_ref: row.try_get("item_ref")?,
        description: row.try_get("description")?,
        unit: row.try_get("unit")?,
        ordered_quantity: row.try_get("ordered_quantity")?,
        shipped_quantity: row.try_get("shipped_quantity")?,
        received_quantity: row.try_get("received_quantity")?,
        transit_variance_quantity: row.try_get("transit_variance_quantity")?,
    })
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
    include_details: bool,
) -> Result<Option<TransferOrder>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_transfer_orders o \
                 WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut order = header(&row)?;
    populate_order_lines(client, tenant, company, std::slice::from_mut(&mut order)).await?;
    if include_details {
        order.shipments = load_shipments(client, tenant, company, id, &order.lines).await?;
        order.receipts =
            load_receipts(client, tenant, company, id, &order.lines, &order.shipments).await?;
        order.events = load_events(client, tenant, company, id).await?;
    }
    Ok(Some(order))
}

pub(crate) async fn find_by_number(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    number: i64,
) -> Result<Option<TransferOrder>> {
    let Some(row) = client
        .query_opt(
            "SELECT id FROM supply_chain_warehouse_transfer_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND transfer_number=$3",
            &[&tenant, &company, &number],
        )
        .await?
    else {
        return Ok(None);
    };
    get(client, tenant, company, row.try_get(0)?, true).await
}

pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    query: TransferOrderQuery,
) -> Result<Vec<TransferOrder>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    let status = query.status.map(|s| s.as_str().to_owned());
    let rows = client
        .query(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_transfer_orders o \
                 WHERE o.tenant_id=$1 AND o.company_id = ANY($2) \
                 AND ($3::text IS NULL OR o.status = $3) \
                 ORDER BY o.transfer_number DESC, o.id DESC LIMIT $4"
            ),
            &[&tenant, &companies, &status, &query.limit],
        )
        .await?;
    let mut orders = rows.iter().map(header).collect::<Result<Vec<_>>>()?;
    populate_lines_multi(client, tenant, &mut orders).await?;
    Ok(orders)
}

async fn populate_order_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    orders: &mut [TransferOrder],
) -> Result<()> {
    if orders.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
    let rows = client
        .query(
            &format!(
                "SELECT transfer_order_id,{LINE_COLS} \
                 FROM supply_chain_warehouse_transfer_order_lines \
                 WHERE tenant_id=$1 AND company_id=$2 AND transfer_order_id = ANY($3) \
                 ORDER BY transfer_order_id, line_number"
            ),
            &[&tenant, &company, &ids],
        )
        .await?;
    let mut map: HashMap<i64, Vec<TransferOrderLine>> = HashMap::new();
    for row in rows {
        let oid: i64 = row.try_get("transfer_order_id")?;
        map.entry(oid).or_default().push(read_order_line(&row)?);
    }
    for order in orders {
        order.lines = map.remove(&order.id).unwrap_or_default();
    }
    Ok(())
}

pub(crate) async fn populate_lines_multi(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    orders: &mut [TransferOrder],
) -> Result<()> {
    if orders.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
    let rows = client
        .query(
            &format!(
                "SELECT transfer_order_id,{LINE_COLS} \
                 FROM supply_chain_warehouse_transfer_order_lines \
                 WHERE tenant_id=$1 AND transfer_order_id = ANY($2) \
                 ORDER BY transfer_order_id, line_number"
            ),
            &[&tenant, &ids],
        )
        .await?;
    let mut map: HashMap<i64, Vec<TransferOrderLine>> = HashMap::new();
    for row in rows {
        let oid: i64 = row.try_get("transfer_order_id")?;
        map.entry(oid).or_default().push(read_order_line(&row)?);
    }
    for order in orders {
        order.lines = map.remove(&order.id).unwrap_or_default();
    }
    Ok(())
}

async fn load_shipments(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
    order_lines: &[TransferOrderLine],
) -> Result<Vec<TransferShipment>> {
    let meta: HashMap<i64, (i32, Option<&str>)> = order_lines
        .iter()
        .map(|l| (l.id, (l.line_number, l.description.as_deref())))
        .collect();
    let shipments_rows = client
        .query(
            "SELECT id,shipment_number,to_char(shipped_on,'YYYY-MM-DD') AS shipped_on,\
             source_location_code,in_transit_location_code,carrier_reference,notes,\
             shipped_by_user_id,shipped_by_impersonator_id,shipped_at \
             FROM supply_chain_warehouse_transfer_shipments \
             WHERE tenant_id=$1 AND company_id=$2 AND transfer_order_id=$3 \
             ORDER BY shipment_number ASC",
            &[&tenant, &company, &order_id],
        )
        .await?;
    let line_rows = client
        .query(
            "SELECT id,shipment_id,transfer_order_line_id,line_number,item_ref,unit,lot_code,\
             shipped_quantity,received_quantity,transit_variance_quantity \
             FROM supply_chain_warehouse_transfer_shipment_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND transfer_order_id=$3 \
             ORDER BY shipment_id, line_number ASC",
            &[&tenant, &company, &order_id],
        )
        .await?;
    let mut lines_by_shipment: HashMap<i64, Vec<TransferShipmentLine>> = HashMap::new();
    for row in line_rows {
        let sid: i64 = row.try_get("shipment_id")?;
        let tol_id: i64 = row.try_get("transfer_order_line_id")?;
        let (order_line_number, description) = meta.get(&tol_id).copied().unwrap_or((0, None));
        lines_by_shipment
            .entry(sid)
            .or_default()
            .push(TransferShipmentLine {
                id: row.try_get("id")?,
                line_number: row.try_get("line_number")?,
                transfer_order_line_id: tol_id,
                order_line_number,
                item_ref: row.try_get("item_ref")?,
                description: description.map(str::to_owned),
                unit: row.try_get("unit")?,
                lot_code: row.try_get("lot_code")?,
                shipped_quantity: row.try_get("shipped_quantity")?,
                received_quantity: row.try_get("received_quantity")?,
                transit_variance_quantity: row.try_get("transit_variance_quantity")?,
            });
    }
    shipments_rows
        .iter()
        .map(|row| {
            let id: i64 = row.try_get("id")?;
            Ok(TransferShipment {
                id,
                shipment_number: row.try_get("shipment_number")?,
                shipped_on: row.try_get("shipped_on")?,
                source_location_code: row.try_get("source_location_code")?,
                in_transit_location_code: row.try_get("in_transit_location_code")?,
                carrier_reference: row.try_get("carrier_reference")?,
                notes: row.try_get("notes")?,
                shipped_by_user_id: row.try_get("shipped_by_user_id")?,
                shipped_by_impersonator_id: row.try_get("shipped_by_impersonator_id")?,
                shipped_at: row.try_get("shipped_at")?,
                lines: lines_by_shipment.remove(&id).unwrap_or_default(),
            })
        })
        .collect()
}

async fn load_receipts(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
    order_lines: &[TransferOrderLine],
    shipments: &[TransferShipment],
) -> Result<Vec<TransferReceipt>> {
    let order_line_meta: HashMap<i64, (i32, Option<&str>)> = order_lines
        .iter()
        .map(|l| (l.id, (l.line_number, l.description.as_deref())))
        .collect();
    let shipment_num_by_id: HashMap<i64, i32> = shipments
        .iter()
        .map(|s| (s.id, s.shipment_number))
        .collect();
    let receipt_rows = client
        .query(
            "SELECT id,receipt_number,to_char(received_on,'YYYY-MM-DD') AS received_on,\
             in_transit_location_code,destination_location_code,notes,\
             received_by_user_id,received_by_impersonator_id,received_at \
             FROM supply_chain_warehouse_transfer_receipts \
             WHERE tenant_id=$1 AND company_id=$2 AND transfer_order_id=$3 \
             ORDER BY receipt_number ASC",
            &[&tenant, &company, &order_id],
        )
        .await?;
    let line_rows = client
        .query(
            "SELECT id,receipt_id,transfer_order_line_id,shipment_id,shipment_line_id,\
             line_number,item_ref,unit,lot_code,received_quantity \
             FROM supply_chain_warehouse_transfer_receipt_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND transfer_order_id=$3 \
             ORDER BY receipt_id, line_number ASC",
            &[&tenant, &company, &order_id],
        )
        .await?;
    let mut lines_by_receipt: HashMap<i64, Vec<TransferReceiptLine>> = HashMap::new();
    for row in line_rows {
        let rid: i64 = row.try_get("receipt_id")?;
        let tol_id: i64 = row.try_get("transfer_order_line_id")?;
        let sid: i64 = row.try_get("shipment_id")?;
        let (order_line_number, description) =
            order_line_meta.get(&tol_id).copied().unwrap_or((0, None));
        let shipment_number = shipment_num_by_id.get(&sid).copied().unwrap_or(0);
        lines_by_receipt
            .entry(rid)
            .or_default()
            .push(TransferReceiptLine {
                id: row.try_get("id")?,
                line_number: row.try_get("line_number")?,
                transfer_order_line_id: tol_id,
                order_line_number,
                shipment_id: sid,
                shipment_number,
                shipment_line_id: row.try_get("shipment_line_id")?,
                item_ref: row.try_get("item_ref")?,
                description: description.map(str::to_owned),
                unit: row.try_get("unit")?,
                lot_code: row.try_get("lot_code")?,
                received_quantity: row.try_get("received_quantity")?,
            });
    }
    receipt_rows
        .iter()
        .map(|row| {
            let id: i64 = row.try_get("id")?;
            Ok(TransferReceipt {
                id,
                receipt_number: row.try_get("receipt_number")?,
                received_on: row.try_get("received_on")?,
                in_transit_location_code: row.try_get("in_transit_location_code")?,
                destination_location_code: row.try_get("destination_location_code")?,
                notes: row.try_get("notes")?,
                received_by_user_id: row.try_get("received_by_user_id")?,
                received_by_impersonator_id: row.try_get("received_by_impersonator_id")?,
                received_at: row.try_get("received_at")?,
                lines: lines_by_receipt.remove(&id).unwrap_or_default(),
            })
        })
        .collect()
}

async fn load_events(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
) -> Result<Vec<TransferEvent>> {
    let rows = client
        .query(
            "SELECT id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at \
             FROM supply_chain_warehouse_transfer_events \
             WHERE tenant_id=$1 AND company_id=$2 AND transfer_order_id=$3 \
             ORDER BY id ASC",
            &[&tenant, &company, &order_id],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let from_raw: Option<String> = row.try_get("from_status")?;
            let to_raw: String = row.try_get("to_status")?;
            Ok(TransferEvent {
                id: row.try_get("id")?,
                from_status: from_raw
                    .as_deref()
                    .map(|s| TransferStatus::parse(s).ok_or(Error::Internal))
                    .transpose()?,
                to_status: TransferStatus::parse(&to_raw).ok_or(Error::Internal)?,
                actor_user_id: row.try_get("actor_user_id")?,
                actor_impersonator_id: row.try_get("actor_impersonator_id")?,
                reason: row.try_get("reason")?,
                occurred_at: row.try_get("occurred_at")?,
            })
        })
        .collect()
}

pub(crate) async fn list_in_transit_in(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    query: &InTransitQuery,
) -> Result<Vec<InTransitLot>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    let item_ref = query
        .item_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let lot_code = query
        .lot_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let rows = client
        .query(
            "SELECT sl.company_id, sl.transfer_order_id, o.transfer_number, o.status AS order_status,\
             sl.shipment_id, s.shipment_number, sl.id AS shipment_line_id,\
             sl.transfer_order_line_id, ol.line_number AS order_line_number,\
             to_char(s.shipped_on,'YYYY-MM-DD') AS shipped_on,\
             s.source_location_code, s.in_transit_location_code, o.destination_location_code,\
             sl.item_ref, ol.description, sl.unit, sl.lot_code,\
             sl.shipped_quantity, sl.received_quantity,\
             (sl.shipped_quantity - sl.received_quantity - sl.transit_variance_quantity) AS in_transit_quantity \
             FROM supply_chain_warehouse_transfer_shipment_lines sl \
             JOIN supply_chain_warehouse_transfer_shipments s \
               ON s.id = sl.shipment_id AND s.company_id = sl.company_id \
             JOIN supply_chain_warehouse_transfer_orders o \
               ON o.id = sl.transfer_order_id AND o.company_id = sl.company_id \
             JOIN supply_chain_warehouse_transfer_order_lines ol \
               ON ol.id = sl.transfer_order_line_id AND ol.company_id = sl.company_id \
             WHERE sl.tenant_id=$1 AND sl.company_id = ANY($2) \
               AND sl.shipped_quantity > sl.received_quantity + sl.transit_variance_quantity \
               AND ($3::text IS NULL OR upper(sl.item_ref) = upper($3)) \
               AND ($4::text IS NULL OR sl.lot_code = $4) \
             ORDER BY o.transfer_number DESC, s.shipment_number ASC, sl.line_number ASC \
             LIMIT $5",
            &[&tenant, &companies, &item_ref, &lot_code, &query.limit],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let status_raw: String = row.try_get("order_status")?;
            let order_status = TransferStatus::parse(&status_raw).ok_or(Error::Internal)?;
            Ok(InTransitLot {
                company_id: row.try_get("company_id")?,
                transfer_order_id: row.try_get("transfer_order_id")?,
                transfer_number: row.try_get("transfer_number")?,
                order_status,
                shipment_id: row.try_get("shipment_id")?,
                shipment_number: row.try_get("shipment_number")?,
                shipment_line_id: row.try_get("shipment_line_id")?,
                transfer_order_line_id: row.try_get("transfer_order_line_id")?,
                order_line_number: row.try_get("order_line_number")?,
                shipped_on: row.try_get("shipped_on")?,
                source_location_code: row.try_get("source_location_code")?,
                in_transit_location_code: row.try_get("in_transit_location_code")?,
                destination_location_code: row.try_get("destination_location_code")?,
                item_ref: row.try_get("item_ref")?,
                description: row.try_get("description")?,
                unit: row.try_get("unit")?,
                lot_code: row.try_get("lot_code")?,
                shipped_quantity: row.try_get("shipped_quantity")?,
                received_quantity: row.try_get("received_quantity")?,
                in_transit_quantity: row.try_get("in_transit_quantity")?,
            })
        })
        .collect()
}

pub(crate) async fn locked(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Option<TransferOrder>> {
    let Some(row) = tx
        .sql()
        .query_opt(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_transfer_orders o \
                 WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=$3 FOR UPDATE"
            ),
            &[&scope.tenant(), &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut order = header(&row)?;
    populate_order_lines(
        tx.sql(),
        scope.tenant(),
        company,
        std::slice::from_mut(&mut order),
    )
    .await?;
    order.shipments = load_shipments(tx.sql(), scope.tenant(), company, id, &order.lines).await?;
    order.receipts = load_receipts(
        tx.sql(),
        scope.tenant(),
        company,
        id,
        &order.lines,
        &order.shipments,
    )
    .await?;
    order.events = load_events(tx.sql(), scope.tenant(), company, id).await?;
    Ok(Some(order))
}

pub(crate) async fn insert_lines(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
    lines: &[ValidOrderLine],
    changes: &mut Vec<Change>,
) -> Result<()> {
    for line in lines {
        let row = sql
            .query_one(
                &format!(
                    "INSERT INTO supply_chain_warehouse_transfer_order_lines \
                     (tenant_id,company_id,transfer_order_id,line_number,item_ref,description,unit,ordered_quantity) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {LINE_COLS}"
                ),
                &[
                    &tenant,
                    &company,
                    &order_id,
                    &line.line_number,
                    &line.item_ref,
                    &line.description,
                    &line.unit,
                    &line.ordered_quantity,
                ],
            )
            .await?;
        let saved = read_order_line(&row)?;
        changes.push(change(
            "transfer_order_line",
            saved.id,
            json!({}),
            order_line_json(order_id, &saved),
        ));
    }
    Ok(())
}

pub(crate) async fn replace_lines(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    order: &TransferOrder,
    lines: &[ValidOrderLine],
    changes: &mut Vec<Change>,
) -> Result<()> {
    for old_line in &order.lines {
        sql.execute(
            "DELETE FROM supply_chain_warehouse_transfer_order_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company, &old_line.id],
        )
        .await?;
        changes.push(change(
            "transfer_order_line",
            old_line.id,
            order_line_json(order.id, old_line),
            json!({}),
        ));
    }
    insert_lines(sql, tenant, company, order.id, lines, changes).await
}

pub(crate) async fn insert_event(
    sql: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    order_id: i64,
    from: Option<TransferStatus>,
    to: TransferStatus,
    reason: Option<&str>,
) -> Result<Change> {
    let from_str = from.map(|s| s.as_str().to_owned());
    let to_str = to.as_str();
    let imp = scope.impersonator().map(|i| i.user());
    let row = sql
        .query_one(
            "INSERT INTO supply_chain_warehouse_transfer_events \
             (tenant_id,company_id,transfer_order_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
            &[
                &scope.tenant(),
                &company,
                &order_id,
                &from_str,
                &to_str,
                &scope.user(),
                &imp,
                &reason,
            ],
        )
        .await?;
    let id: i64 = row.try_get(0)?;
    Ok(change(
        "transfer_event",
        id,
        json!({}),
        json!({
            "transfer_order_id": order_id,
            "from_status": from_str,
            "to_status": to_str,
            "actor_user_id": scope.user(),
            "actor_impersonator_id": imp,
            "reason": reason,
        }),
    ))
}

pub(crate) fn total_ordered(order: &TransferOrder) -> Decimal {
    order.lines.iter().map(|l| l.ordered_quantity).sum()
}

pub(crate) fn total_shipped(order: &TransferOrder) -> Decimal {
    order.lines.iter().map(|l| l.shipped_quantity).sum()
}

pub(crate) fn total_received(order: &TransferOrder) -> Decimal {
    order.lines.iter().map(|l| l.received_quantity).sum()
}

pub(crate) fn total_in_transit(order: &TransferOrder) -> Decimal {
    order.lines.iter().map(|l| l.in_transit_quantity()).sum()
}
