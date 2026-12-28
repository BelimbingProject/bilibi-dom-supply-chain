//! Private SQL reads, locks and Change builders for picking lists and confirmed sales orders.
use crate::picking_types::{
    ConfirmedSalesOrder, ConfirmedSalesOrderLine, PickingAllocation, PickingEvent, PickingList,
    PickingListLine, PickingListQuery, PickingStatus, SalesOrderQuery,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

pub(crate) const HEADER: &str = "\
    p.id,p.company_id,p.picking_number,p.status,p.warehouse_location_code,\
    p.sales_order_id,p.sales_order_number,p.customer_kind,p.customer_id,p.customer_code,\
    p.reference,p.notes,p.cancel_reason,\
    p.created_by_user_id,p.created_by_impersonator_id,\
    p.picked_at,p.packed_at,\
    p.cancelled_by_user_id,p.cancelled_by_impersonator_id,p.cancelled_at,\
    p.rule_revision,p.created_at,p.updated_at";

pub(crate) fn header(row: &Row) -> Result<PickingList> {
    let status_raw: String = row.try_get("status")?;
    let status = PickingStatus::parse(&status_raw).ok_or(Error::Internal)?;
    Ok(PickingList {
        id: row.try_get("id")?,
        company_id: row.try_get("company_id")?,
        picking_number: row.try_get("picking_number")?,
        status,
        warehouse_location_code: row.try_get("warehouse_location_code")?,
        sales_order_id: row.try_get("sales_order_id")?,
        sales_order_number: row.try_get("sales_order_number")?,
        customer_kind: row.try_get("customer_kind")?,
        customer_id: row.try_get("customer_id")?,
        customer_code: row.try_get("customer_code")?,
        reference: row.try_get("reference")?,
        notes: row.try_get("notes")?,
        cancel_reason: row.try_get("cancel_reason")?,
        created_by_user_id: row.try_get("created_by_user_id")?,
        created_by_impersonator_id: row.try_get("created_by_impersonator_id")?,
        picked_at: row.try_get("picked_at")?,
        packed_at: row.try_get("packed_at")?,
        cancelled_by_user_id: row.try_get("cancelled_by_user_id")?,
        cancelled_by_impersonator_id: row.try_get("cancelled_by_impersonator_id")?,
        cancelled_at: row.try_get("cancelled_at")?,
        revision: row.try_get("rule_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        lines: Vec::new(),
        allocations: Vec::new(),
        events: Vec::new(),
    })
}

pub(crate) fn header_json(list: &PickingList) -> Value {
    json!({
        "picking_number": list.picking_number,
        "status": list.status.as_str(),
        "warehouse_location_code": list.warehouse_location_code,
        "sales_order_id": list.sales_order_id,
        "sales_order_number": list.sales_order_number,
        "customer_code": list.customer_code,
        "reference": list.reference,
        "notes": list.notes,
        "cancel_reason": list.cancel_reason,
        "revision": list.revision,
    })
}

pub(crate) fn line_json(line: &PickingListLine) -> Value {
    json!({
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
    })
}

pub(crate) fn change(kind: &str, id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: kind.into(),
        id,
        old,
        new,
    }
}

pub(crate) async fn insert_event(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company: i64,
    picking_list_id: i64,
    from: Option<PickingStatus>,
    to: PickingStatus,
    reason: Option<&str>,
) -> Result<Change> {
    let from_str = from.map(PickingStatus::as_str);
    let to_str = to.as_str();
    let imp = scope.impersonator().map(|i| i.user());
    let row = sql
        .query_one(
            "INSERT INTO supply_chain_warehouse_picking_events \
             (tenant_id,company_id,picking_list_id,from_status,to_status,\
              actor_user_id,actor_impersonator_id,reason) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
            &[
                &scope.tenant(),
                &company,
                &picking_list_id,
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
        "picking_event",
        id,
        json!({}),
        json!({
            "picking_list_id": picking_list_id,
            "from_status": from_str,
            "to_status": to_str,
            "reason": reason,
        }),
    ))
}

pub(crate) async fn list_in<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    companies: &[i64],
    query: PickingListQuery,
) -> Result<Vec<PickingList>> {
    let status_raw = query.status.map(PickingStatus::as_str);
    let rows = client
        .query(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_picking_lists p \
                 WHERE p.tenant_id=$1 AND p.company_id = ANY($2) \
                   AND ($3::text IS NULL OR p.status=$3) \
                 ORDER BY p.id DESC LIMIT $4"
            ),
            &[&tenant, &companies, &status_raw, &query.limit],
        )
        .await?;
    let mut lists = Vec::with_capacity(rows.len());
    for row in rows {
        lists.push(header(&row)?);
    }
    if lists.is_empty() {
        return Ok(lists);
    }
    let ids: Vec<i64> = lists.iter().map(|l| l.id).collect();
    let lines_by_list = load_lines(client, tenant, &ids).await?;
    for list in &mut lists {
        if let Some(lines) = lines_by_list.get(&list.id) {
            list.lines = lines.clone();
        }
    }
    Ok(lists)
}

pub(crate) async fn get<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    id: i64,
    full: bool,
) -> Result<Option<PickingList>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_picking_lists p \
                 WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut list = header(&row)?;
    let ids = [id];
    let lines_by_list = load_lines(client, tenant, &ids).await?;
    if let Some(lines) = lines_by_list.get(&id) {
        list.lines = lines.clone();
    }
    if full {
        list.allocations = load_allocations(client, tenant, company, id).await?;
        list.events = load_events(client, tenant, company, id).await?;
    }
    Ok(Some(list))
}

pub(crate) async fn locked(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Option<PickingList>> {
    let Some(row) = tx
        .sql()
        .query_opt(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_picking_lists p \
                 WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.id=$3 FOR UPDATE"
            ),
            &[&scope.tenant(), &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut list = header(&row)?;
    let ids = [id];
    let lines_by_list = load_lines(tx.sql(), scope.tenant(), &ids).await?;
    if let Some(lines) = lines_by_list.get(&id) {
        list.lines = lines.clone();
    }
    list.allocations = load_allocations(tx.sql(), scope.tenant(), company, id).await?;
    list.events = load_events(tx.sql(), scope.tenant(), company, id).await?;
    Ok(Some(list))
}

async fn load_lines<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<PickingListLine>>> {
    let rows = client
        .query(
            "SELECT id,picking_list_id,line_number,source_order_line_number,product_id,\
             item_ref,description,unit,bin_code,pick_sequence,\
             requested_quantity,picked_quantity,short_quantity,short_reason \
             FROM supply_chain_warehouse_picking_list_lines \
             WHERE tenant_id=$1 AND picking_list_id = ANY($2) \
             ORDER BY picking_list_id, pick_sequence, line_number",
            &[&tenant, &ids],
        )
        .await?;
    let mut map: HashMap<i64, Vec<PickingListLine>> = HashMap::new();
    for row in rows {
        let list_id: i64 = row.try_get("picking_list_id")?;
        map.entry(list_id).or_default().push(PickingListLine {
            id: row.try_get("id")?,
            line_number: row.try_get("line_number")?,
            source_order_line_number: row.try_get("source_order_line_number")?,
            product_id: row.try_get("product_id")?,
            item_ref: row.try_get("item_ref")?,
            description: row.try_get("description")?,
            unit: row.try_get("unit")?,
            bin_code: row.try_get("bin_code")?,
            pick_sequence: row.try_get("pick_sequence")?,
            requested_quantity: row.try_get("requested_quantity")?,
            picked_quantity: row.try_get("picked_quantity")?,
            short_quantity: row.try_get("short_quantity")?,
            short_reason: row.try_get("short_reason")?,
        });
    }
    Ok(map)
}

async fn load_allocations<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    picking_list_id: i64,
) -> Result<Vec<PickingAllocation>> {
    let rows = client
        .query(
            "SELECT a.id,a.picking_list_line_id,l.line_number AS order_line_number,\
             a.pick_number,a.line_number,a.item_ref,l.description,a.unit,a.lot_code,\
             a.picked_quantity,a.packed_quantity,a.picked_by_user_id,\
             a.picked_by_impersonator_id,a.picked_at \
             FROM supply_chain_warehouse_picking_allocations a \
             JOIN supply_chain_warehouse_picking_list_lines l \
               ON l.id=a.picking_list_line_id AND l.company_id=a.company_id \
             WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.picking_list_id=$3 \
             ORDER BY a.pick_number, a.line_number",
            &[&tenant, &company, &picking_list_id],
        )
        .await?;
    let mut allocs = Vec::with_capacity(rows.len());
    for row in rows {
        allocs.push(PickingAllocation {
            id: row.try_get("id")?,
            picking_list_line_id: row.try_get("picking_list_line_id")?,
            order_line_number: row.try_get("order_line_number")?,
            pick_number: row.try_get("pick_number")?,
            line_number: row.try_get("line_number")?,
            item_ref: row.try_get("item_ref")?,
            description: row.try_get("description")?,
            unit: row.try_get("unit")?,
            lot_code: row.try_get("lot_code")?,
            picked_quantity: row.try_get("picked_quantity")?,
            packed_quantity: row.try_get("packed_quantity")?,
            picked_by_user_id: row.try_get("picked_by_user_id")?,
            picked_by_impersonator_id: row.try_get("picked_by_impersonator_id")?,
            picked_at: row.try_get("picked_at")?,
        });
    }
    Ok(allocs)
}

async fn load_events<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    picking_list_id: i64,
) -> Result<Vec<PickingEvent>> {
    let rows = client
        .query(
            "SELECT id,from_status,to_status,actor_user_id,actor_impersonator_id,\
             reason,occurred_at \
             FROM supply_chain_warehouse_picking_events \
             WHERE tenant_id=$1 AND company_id=$2 AND picking_list_id=$3 \
             ORDER BY id ASC",
            &[&tenant, &company, &picking_list_id],
        )
        .await?;
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        let from_raw: Option<String> = row.try_get("from_status")?;
        let to_raw: String = row.try_get("to_status")?;
        events.push(PickingEvent {
            id: row.try_get("id")?,
            from_status: from_raw
                .as_deref()
                .map(|s| PickingStatus::parse(s).ok_or(Error::Internal))
                .transpose()?,
            to_status: PickingStatus::parse(&to_raw).ok_or(Error::Internal)?,
            actor_user_id: row.try_get("actor_user_id")?,
            actor_impersonator_id: row.try_get("actor_impersonator_id")?,
            reason: row.try_get("reason")?,
            occurred_at: row.try_get("occurred_at")?,
        });
    }
    Ok(events)
}

pub(crate) fn sales_order_row(row: &Row) -> Result<ConfirmedSalesOrder> {
    Ok(ConfirmedSalesOrder {
        id: row.try_get("id")?,
        company_id: row.try_get("company_id")?,
        sales_order_id: row.try_get("sales_order_id")?,
        sales_order_number: row.try_get("sales_order_number")?,
        sales_order_revision: row.try_get("sales_order_revision")?,
        status: row.try_get("status")?,
        customer_kind: row.try_get("customer_kind")?,
        customer_id: row.try_get("customer_id")?,
        customer_code: row.try_get("customer_code")?,
        part_count: row.try_get("part_count")?,
        parts_received: row.try_get("parts_received")?,
        confirmed_at: row.try_get("confirmed_at")?,
        cancelled_at: row.try_get("cancelled_at")?,
        lines: Vec::new(),
    })
}

pub(crate) async fn load_sales_order_lines<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    orders: &mut [ConfirmedSalesOrder],
) -> Result<()> {
    if orders.is_empty() {
        return Ok(());
    }
    let wso_ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
    let lrows = client
        .query(
            "SELECT l.id,l.warehouse_sales_order_id,l.line_number,l.product_id,\
             l.item_ref,l.description,l.unit,l.ordered_quantity,\
             COALESCE((\
               SELECT sum(pl.requested_quantity - pl.short_quantity) \
               FROM supply_chain_warehouse_picking_list_lines pl \
               JOIN supply_chain_warehouse_picking_lists p \
                 ON p.id=pl.picking_list_id AND p.company_id=pl.company_id \
               WHERE p.tenant_id=l.tenant_id AND p.company_id=l.company_id \
                 AND p.sales_order_id=l.sales_order_id \
                 AND p.status <> 'cancelled' \
                 AND pl.source_order_line_number=l.line_number\
             ), 0) AS allocated_quantity \
             FROM supply_chain_warehouse_sales_order_lines l \
             WHERE l.tenant_id=$1 AND l.warehouse_sales_order_id = ANY($2) \
             ORDER BY l.warehouse_sales_order_id, l.line_number",
            &[&tenant, &wso_ids],
        )
        .await?;
    let mut lines_map: HashMap<i64, Vec<ConfirmedSalesOrderLine>> = HashMap::new();
    for row in lrows {
        let wso_id: i64 = row.try_get("warehouse_sales_order_id")?;
        lines_map
            .entry(wso_id)
            .or_default()
            .push(ConfirmedSalesOrderLine {
                id: row.try_get("id")?,
                line_number: row.try_get("line_number")?,
                product_id: row.try_get("product_id")?,
                item_ref: row.try_get("item_ref")?,
                description: row.try_get("description")?,
                unit: row.try_get("unit")?,
                ordered_quantity: row.try_get("ordered_quantity")?,
                allocated_quantity: row.try_get("allocated_quantity")?,
            });
    }
    for order in orders {
        if let Some(lines) = lines_map.remove(&order.id) {
            order.lines = lines;
        }
    }
    Ok(())
}

/// Lists confirmed sales orders received via Commerce `order_confirmed` events
/// together with their open (unallocated) quantities across active picking lists.
pub(crate) async fn list_sales_orders_in<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    companies: &[i64],
    query: SalesOrderQuery,
) -> Result<Vec<ConfirmedSalesOrder>> {
    let rows = client
        .query(
            "SELECT o.id,o.company_id,o.sales_order_id,o.sales_order_number,o.sales_order_revision,\
             o.status,o.customer_kind,o.customer_id,o.customer_code,o.part_count,o.parts_received,\
             o.confirmed_at,o.cancelled_at \
             FROM supply_chain_warehouse_sales_orders o \
             WHERE o.tenant_id=$1 AND o.company_id = ANY($2) \
               AND ($3::boolean = false OR (\
                 o.status='confirmed' \
                 AND EXISTS (\
                   SELECT 1 FROM supply_chain_warehouse_sales_order_lines l \
                   WHERE l.tenant_id=o.tenant_id AND l.warehouse_sales_order_id=o.id \
                     AND l.ordered_quantity > COALESCE((\
                       SELECT sum(pl.requested_quantity - pl.short_quantity) \
                       FROM supply_chain_warehouse_picking_list_lines pl \
                       JOIN supply_chain_warehouse_picking_lists p \
                         ON p.id=pl.picking_list_id AND p.company_id=pl.company_id \
                       WHERE p.tenant_id=l.tenant_id AND p.company_id=l.company_id \
                         AND p.sales_order_id=l.sales_order_id \
                         AND p.status <> 'cancelled' \
                         AND pl.source_order_line_number=l.line_number\
                     ), 0)\
                 )\
               )) \
             ORDER BY o.id DESC LIMIT $4",
            &[&tenant, &companies, &query.open_only, &query.limit],
        )
        .await?;
    let mut orders = Vec::with_capacity(rows.len());
    for row in rows {
        orders.push(sales_order_row(&row)?);
    }
    load_sales_order_lines(client, tenant, &mut orders).await?;
    Ok(orders)
}

pub(crate) async fn get_sales_order<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    sales_order_id: i64,
) -> Result<Option<ConfirmedSalesOrder>> {
    let Some(row) = client
        .query_opt(
            "SELECT id,company_id,sales_order_id,sales_order_number,sales_order_revision,\
             status,customer_kind,customer_id,customer_code,part_count,parts_received,\
             confirmed_at,cancelled_at \
             FROM supply_chain_warehouse_sales_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3",
            &[&tenant, &company, &sales_order_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut orders = vec![sales_order_row(&row)?];
    load_sales_order_lines(client, tenant, &mut orders).await?;
    Ok(orders.pop())
}

pub(crate) async fn list_location_codes<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
) -> Result<Vec<String>> {
    let rows = client
        .query(
            "SELECT DISTINCT code FROM (\
               SELECT warehouse_location_code AS code \
               FROM supply_chain_warehouse_picking_lists \
               WHERE tenant_id=$1 AND company_id=$2 \
               UNION \
               SELECT source_location_code AS code \
               FROM supply_chain_warehouse_transfer_orders \
               WHERE tenant_id=$1 AND company_id=$2 \
               UNION \
               SELECT destination_location_code AS code \
               FROM supply_chain_warehouse_transfer_orders \
               WHERE tenant_id=$1 AND company_id=$2\
             ) AS locations \
             WHERE code IS NOT NULL AND code <> '' \
             ORDER BY code ASC \
             LIMIT 100",
            &[&tenant, &company],
        )
        .await?;
    let mut codes = Vec::with_capacity(rows.len());
    for row in rows {
        codes.push(row.try_get(0)?);
    }
    Ok(codes)
}
