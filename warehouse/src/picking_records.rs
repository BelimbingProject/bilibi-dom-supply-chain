//! Private SQL reads, locks and Change builders for picking lists and confirmed sales orders.
use crate::picking_types::{
    ConfirmedSalesOrder, ConfirmedSalesOrderLine, PickingAllocation, PickingEvent, PickingList,
    PickingListLine, PickingListQuery, PickingStatus, SalesOrderQuery,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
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

pub(crate) fn line_json(picking_list_id: i64, line: &PickingListLine) -> Value {
    json!({
        "picking_list_id": picking_list_id,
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

pub(crate) fn pluralize_unit(qty: rust_decimal::Decimal, unit: &str) -> String {
    let u = unit.trim();
    if u.is_empty() || qty == rust_decimal::Decimal::ONE {
        return u.to_owned();
    }
    let is_word = u.len() >= 3
        && u.bytes().all(|b| b.is_ascii_lowercase())
        && !u.ends_with('s')
        && u.bytes()
            .any(|b| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y'));
    if !is_word {
        return u.to_owned();
    }
    if u.ends_with("ch") || u.ends_with("sh") || u.ends_with('x') || u.ends_with('z') {
        format!("{u}es")
    } else if let Some(stem) = u.strip_suffix('y') {
        let prev = stem.as_bytes().last().copied().unwrap_or_default();
        if matches!(prev, b'a' | b'e' | b'i' | b'o' | b'u') {
            format!("{u}s")
        } else {
            format!("{stem}ies")
        }
    } else {
        format!("{u}s")
    }
}

pub(crate) fn quantity_unit(qty: rust_decimal::Decimal, unit: &str) -> String {
    let shown = bilibi_locale::quantity(qty);
    let u = pluralize_unit(qty, unit);
    if u.is_empty() {
        shown
    } else {
        format!("{shown} {u}")
    }
}

pub(crate) fn pick_event_note(
    pick_number: i32,
    lines: &[PickingListLine],
    allocations: &[crate::validate::ValidLotAllocation],
    short_picks: &[crate::picking_validate::ValidShortPick],
) -> String {
    let mut parts = vec![format!("Pick #{pick_number}")];
    let mut picked_by_unit = std::collections::BTreeMap::<&str, rust_decimal::Decimal>::new();
    for alloc in allocations {
        *picked_by_unit.entry(alloc.unit.as_str()).or_default() += alloc.quantity;
    }
    if !picked_by_unit.is_empty() {
        let picked = picked_by_unit
            .into_iter()
            .map(|(unit, qty)| quantity_unit(qty, unit))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("{picked} picked"));
    }
    if !short_picks.is_empty() {
        let multiple = lines.len() > 1;
        let shorts = short_picks
            .iter()
            .map(|sp| {
                let line = lines.iter().find(|l| l.id == sp.picking_list_line_id);
                let unit = line.map(|l| l.unit.as_str()).unwrap_or("");
                let qty_u = quantity_unit(sp.short_quantity, unit);
                let label = if multiple {
                    line.map(|l| format!(" ({})", l.item_ref))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                format!("{qty_u} short{label}: {}", sp.reason)
            })
            .collect::<Vec<_>>()
            .join("; ");
        parts.push(shorts);
    }
    parts.join(" · ").chars().take(500).collect()
}

pub(crate) fn event_records_short_pick(reason: Option<&str>) -> bool {
    let Some(note) = reason else {
        return false;
    };
    if note.contains("(includes short pick)") {
        return true;
    }
    note.split(" · ")
        .skip(1)
        .any(|segment| segment.contains(" short: ") || segment.contains(" short ("))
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

pub(crate) async fn load_lines<C: GenericClient + Sync>(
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
            pick_limit: None,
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

fn sales_order_row(row: &Row) -> Result<ConfirmedSalesOrder> {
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

impl crate::Warehouse {
    pub(crate) async fn sales_orders(
        &self,
        client: bilibi_ports::PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        target: Option<&[i64]>,
        query: SalesOrderQuery,
    ) -> Result<Vec<ConfirmedSalesOrder>> {
        let shipments = self.shipments_for(client, scope, companies, target).await?;
        self.sales_orders_with_shipments(client, scope, companies, target, &shipments, query)
            .await
    }

    pub(crate) async fn sales_orders_with_shipments(
        &self,
        client: bilibi_ports::PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        target: Option<&[i64]>,
        shipments: &Value,
        query: SalesOrderQuery,
    ) -> Result<Vec<ConfirmedSalesOrder>> {
        let sql = format!(
            "{}, selected AS (
                SELECT o.* FROM supply_chain_warehouse_sales_orders o
                WHERE o.tenant_id=$1 AND o.company_id=ANY($2)
                  AND ($4 IS NULL OR o.sales_order_id=ANY($4))
                  AND (NOT $5 OR (o.status='confirmed' AND EXISTS (
                      SELECT 1 FROM balances b WHERE b.warehouse_sales_order_id=o.id AND b.balance>0
                  )))
                ORDER BY o.id DESC LIMIT $6
             )
             SELECT o.*, b.id AS source_id, b.line_number,b.product_id,b.item_ref,
                    b.description,b.unit,b.ordered_quantity,b.allocated_quantity,b.shipped_elsewhere
             FROM selected o LEFT JOIN balances b ON b.warehouse_sales_order_id=o.id
             ORDER BY o.id DESC,b.line_number",
            crate::sales_balance::BALANCES
        );
        let rows = bilibi_ports::on_client!(client, |c| c
            .query(
                &sql,
                &[
                    &scope.tenant(),
                    &companies,
                    &shipments,
                    &target,
                    &query.open_only,
                    &query.limit
                ]
            )
            .await)?;
        let mut orders = Vec::new();
        for group in rows.chunk_by(|a, b| a.get::<_, i64>("id") == b.get::<_, i64>("id")) {
            let mut order = sales_order_row(&group[0])?;
            for row in group {
                if let Some(id) = row.try_get("source_id")? {
                    order.lines.push(ConfirmedSalesOrderLine {
                        id,
                        line_number: row.try_get("line_number")?,
                        product_id: row.try_get("product_id")?,
                        item_ref: row.try_get("item_ref")?,
                        description: row.try_get("description")?,
                        unit: row.try_get("unit")?,
                        ordered_quantity: row.try_get("ordered_quantity")?,
                        allocated_quantity: row.try_get("allocated_quantity")?,
                        shipped_elsewhere: row.try_get("shipped_elsewhere")?,
                    });
                }
            }
            orders.push(order);
        }
        Ok(orders)
    }

    pub(crate) async fn sales_order(
        &self,
        client: bilibi_ports::PortClient<'_>,
        scope: &Scope,
        company: i64,
        order_id: i64,
    ) -> Result<Option<ConfirmedSalesOrder>> {
        Ok(self
            .sales_orders(
                client,
                scope,
                &[company],
                Some(&[order_id]),
                SalesOrderQuery {
                    open_only: false,
                    limit: 1,
                },
            )
            .await?
            .pop())
    }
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

#[derive(Clone, Debug)]
pub(crate) struct KnownItemOption {
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
}

#[derive(Clone, Debug)]
pub(crate) struct KnownBinOption {
    pub bin_code: String,
    pub warehouse_location_code: String,
}

#[derive(Clone, Debug)]
pub(crate) struct KnownLotOption {
    pub item_ref: String,
    pub lot_code: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PackingChoiceOptions {
    pub package_types: Vec<String>,
    pub weight_units: Vec<String>,
    pub dimension_units: Vec<String>,
}

pub(crate) async fn list_picking_line_options<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
) -> Result<(Vec<KnownItemOption>, Vec<String>, Vec<KnownBinOption>)> {
    let item_rows = client
        .query(
            "SELECT DISTINCT ON (upper(item_ref)) item_ref, description, unit FROM (\
               SELECT id, item_ref, description, unit, 1 AS src \
               FROM supply_chain_warehouse_picking_list_lines \
               WHERE tenant_id=$1 AND company_id=$2 AND btrim(item_ref) <> '' AND btrim(unit) <> '' \
               UNION ALL \
               SELECT id, item_ref, description, unit, 2 AS src \
               FROM supply_chain_warehouse_sales_order_lines \
               WHERE tenant_id=$1 AND company_id=$2 AND btrim(item_ref) <> '' AND btrim(unit) <> '' \
               UNION ALL \
               SELECT id, item_ref, description, unit, 3 AS src \
               FROM supply_chain_warehouse_transfer_order_lines \
               WHERE tenant_id=$1 AND company_id=$2 AND btrim(item_ref) <> '' AND btrim(unit) <> '' \
             ) AS items \
             ORDER BY upper(item_ref), src ASC, id DESC \
             LIMIT 200",
            &[&tenant, &company],
        )
        .await?;
    let mut items = Vec::with_capacity(item_rows.len());
    for row in item_rows {
        items.push(KnownItemOption {
            item_ref: row.try_get(0)?,
            description: row.try_get(1)?,
            unit: row.try_get(2)?,
        });
    }

    let unit_rows = client
        .query(
            "SELECT DISTINCT unit FROM (\
               SELECT unit FROM supply_chain_warehouse_picking_list_lines \
               WHERE tenant_id=$1 AND company_id=$2 \
               UNION \
               SELECT unit FROM supply_chain_warehouse_sales_order_lines \
               WHERE tenant_id=$1 AND company_id=$2 \
               UNION \
               SELECT unit FROM supply_chain_warehouse_transfer_order_lines \
               WHERE tenant_id=$1 AND company_id=$2\
             ) AS units \
             WHERE unit IS NOT NULL AND btrim(unit) <> '' \
             ORDER BY unit ASC \
             LIMIT 100",
            &[&tenant, &company],
        )
        .await?;
    let mut units = Vec::with_capacity(unit_rows.len());
    for row in unit_rows {
        units.push(row.try_get(0)?);
    }

    let bin_rows = client
        .query(
            "SELECT DISTINCT l.bin_code, p.warehouse_location_code \
             FROM supply_chain_warehouse_picking_list_lines l \
             JOIN supply_chain_warehouse_picking_lists p \
               ON p.id = l.picking_list_id AND p.company_id = l.company_id \
             WHERE l.tenant_id=$1 AND l.company_id=$2 \
               AND l.bin_code IS NOT NULL AND btrim(l.bin_code) <> '' \
             ORDER BY l.bin_code ASC, p.warehouse_location_code ASC \
             LIMIT 200",
            &[&tenant, &company],
        )
        .await?;
    let mut bins = Vec::with_capacity(bin_rows.len());
    for row in bin_rows {
        bins.push(KnownBinOption {
            bin_code: row.try_get(0)?,
            warehouse_location_code: row.try_get(1)?,
        });
    }

    Ok((items, units, bins))
}

pub(crate) async fn list_lot_codes<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    item_refs: &[String],
) -> Result<Vec<KnownLotOption>> {
    let keys: Vec<String> = item_refs
        .iter()
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT DISTINCT item_ref, lot_code FROM (\
               SELECT a.item_ref, a.lot_code \
               FROM supply_chain_warehouse_picking_allocations a \
               WHERE a.tenant_id=$1 AND a.company_id=$2 \
                 AND upper(a.item_ref) = ANY($3::text[]) \
                 AND a.lot_code IS NOT NULL AND btrim(a.lot_code) <> '' \
               UNION \
               SELECT l.item_ref, sl.lot_code \
               FROM supply_chain_warehouse_transfer_shipment_lines sl \
               JOIN supply_chain_warehouse_transfer_order_lines l \
                 ON l.id = sl.transfer_order_line_id AND l.company_id = sl.company_id \
               WHERE sl.tenant_id=$1 AND sl.company_id=$2 \
                 AND upper(l.item_ref) = ANY($3::text[]) \
                 AND sl.lot_code IS NOT NULL AND btrim(sl.lot_code) <> ''\
             ) AS lots \
             ORDER BY item_ref ASC, lot_code ASC \
             LIMIT 200",
            &[&tenant, &company, &keys],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(KnownLotOption {
            item_ref: row.try_get(0)?,
            lot_code: row.try_get(1)?,
        });
    }
    Ok(out)
}

pub(crate) async fn list_packing_choice_options<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
) -> Result<PackingChoiceOptions> {
    let type_rows = client
        .query(
            "SELECT DISTINCT btrim(package_type) AS v \
             FROM supply_chain_warehouse_packing_packages \
             WHERE tenant_id=$1 AND company_id=$2 AND btrim(package_type) <> '' \
             ORDER BY v ASC LIMIT 100",
            &[&tenant, &company],
        )
        .await?;
    let weight_rows = client
        .query(
            "SELECT DISTINCT btrim(weight_unit) AS v \
             FROM supply_chain_warehouse_packing_packages \
             WHERE tenant_id=$1 AND company_id=$2 AND weight_unit IS NOT NULL AND btrim(weight_unit) <> '' \
             ORDER BY v ASC LIMIT 100",
            &[&tenant, &company],
        )
        .await?;
    let dim_rows = client
        .query(
            "SELECT DISTINCT btrim(dimension_unit) AS v \
             FROM supply_chain_warehouse_packing_packages \
             WHERE tenant_id=$1 AND company_id=$2 AND dimension_unit IS NOT NULL AND btrim(dimension_unit) <> '' \
             ORDER BY v ASC LIMIT 100",
            &[&tenant, &company],
        )
        .await?;
    Ok(PackingChoiceOptions {
        package_types: type_rows.into_iter().map(|r| r.get(0)).collect(),
        weight_units: weight_rows.into_iter().map(|r| r.get(0)).collect(),
        dimension_units: dim_rows.into_iter().map(|r| r.get(0)).collect(),
    })
}
