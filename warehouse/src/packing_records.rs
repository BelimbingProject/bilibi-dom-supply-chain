//! Private SQL reads, locks and Change builders for packing lists.
use crate::picking_types::{
    PackingEvent, PackingList, PackingListQuery, PackingPackage, PackingPackageLine, PackingStatus,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

pub(crate) const HEADER: &str = "\
    pk.id,pk.company_id,pk.packing_number,pk.picking_list_id,p.picking_number,\
    pk.status,pk.warehouse_location_code,\
    pk.sales_order_id,pk.sales_order_number,pk.customer_kind,pk.customer_id,pk.customer_code,\
    pk.ship_to,pk.reference,pk.notes,pk.matched_delivery_id,pk.matched_delivery_number,\
    pk.cancel_reason,\
    pk.created_by_user_id,pk.created_by_impersonator_id,\
    pk.packed_by_user_id,pk.packed_by_impersonator_id,pk.packed_at,\
    pk.cancelled_by_user_id,pk.cancelled_by_impersonator_id,pk.cancelled_at,\
    pk.rule_revision,pk.created_at,pk.updated_at";

pub(crate) fn header(row: &Row) -> Result<PackingList> {
    let status_raw: String = row.try_get("status")?;
    let status = PackingStatus::parse(&status_raw).ok_or(Error::Internal)?;
    Ok(PackingList {
        id: row.try_get("id")?,
        company_id: row.try_get("company_id")?,
        packing_number: row.try_get("packing_number")?,
        picking_list_id: row.try_get("picking_list_id")?,
        picking_number: row.try_get("picking_number")?,
        status,
        warehouse_location_code: row.try_get("warehouse_location_code")?,
        sales_order_id: row.try_get("sales_order_id")?,
        sales_order_number: row.try_get("sales_order_number")?,
        customer_kind: row.try_get("customer_kind")?,
        customer_id: row.try_get("customer_id")?,
        customer_code: row.try_get("customer_code")?,
        ship_to: row.try_get("ship_to")?,
        reference: row.try_get("reference")?,
        notes: row.try_get("notes")?,
        matched_delivery_id: row.try_get("matched_delivery_id")?,
        matched_delivery_number: row.try_get("matched_delivery_number")?,
        cancel_reason: row.try_get("cancel_reason")?,
        created_by_user_id: row.try_get("created_by_user_id")?,
        created_by_impersonator_id: row.try_get("created_by_impersonator_id")?,
        packed_by_user_id: row.try_get("packed_by_user_id")?,
        packed_by_impersonator_id: row.try_get("packed_by_impersonator_id")?,
        packed_at: row.try_get("packed_at")?,
        cancelled_by_user_id: row.try_get("cancelled_by_user_id")?,
        cancelled_by_impersonator_id: row.try_get("cancelled_by_impersonator_id")?,
        cancelled_at: row.try_get("cancelled_at")?,
        revision: row.try_get("rule_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        packages: Vec::new(),
        events: Vec::new(),
    })
}

pub(crate) fn header_json(list: &PackingList) -> Value {
    json!({
        "packing_number": list.packing_number,
        "picking_list_id": list.picking_list_id,
        "status": list.status.as_str(),
        "warehouse_location_code": list.warehouse_location_code,
        "sales_order_id": list.sales_order_id,
        "sales_order_number": list.sales_order_number,
        "ship_to": list.ship_to,
        "reference": list.reference,
        "notes": list.notes,
        "matched_delivery_id": list.matched_delivery_id,
        "matched_delivery_number": list.matched_delivery_number,
        "cancel_reason": list.cancel_reason,
        "revision": list.revision,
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
    packing_list_id: i64,
    from: Option<PackingStatus>,
    to: PackingStatus,
    reason: Option<&str>,
) -> Result<Change> {
    let from_str = from.map(PackingStatus::as_str);
    let to_str = to.as_str();
    let imp = scope.impersonator().map(|i| i.user());
    let row = sql
        .query_one(
            "INSERT INTO supply_chain_warehouse_packing_events \
             (tenant_id,company_id,packing_list_id,from_status,to_status,\
              actor_user_id,actor_impersonator_id,reason) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
            &[
                &scope.tenant(),
                &company,
                &packing_list_id,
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
        "packing_event",
        id,
        json!({}),
        json!({
            "packing_list_id": packing_list_id,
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
    query: PackingListQuery,
) -> Result<Vec<PackingList>> {
    let status_raw = query.status.map(PackingStatus::as_str);
    let rows = client
        .query(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_packing_lists pk \
                 JOIN supply_chain_warehouse_picking_lists p \
                   ON p.id=pk.picking_list_id AND p.company_id=pk.company_id \
                 WHERE pk.tenant_id=$1 AND pk.company_id = ANY($2) \
                   AND ($3::text IS NULL OR pk.status=$3) \
                   AND ($4::bigint IS NULL OR pk.picking_list_id=$4) \
                 ORDER BY pk.id DESC LIMIT $5"
            ),
            &[
                &tenant,
                &companies,
                &status_raw,
                &query.picking_list_id,
                &query.limit,
            ],
        )
        .await?;
    attach_packages(client, tenant, rows).await
}

/// Every packing list on one picking list. The detail grid shows them all,
/// so this read is not cut at the agent list cap.
pub(crate) async fn list_for_picking<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    picking_list_id: i64,
) -> Result<Vec<PackingList>> {
    let rows = client
        .query(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_packing_lists pk \
                 JOIN supply_chain_warehouse_picking_lists p \
                   ON p.id=pk.picking_list_id AND p.company_id=pk.company_id \
                 WHERE pk.tenant_id=$1 AND pk.company_id=$2 AND pk.picking_list_id=$3 \
                 ORDER BY pk.id DESC"
            ),
            &[&tenant, &company, &picking_list_id],
        )
        .await?;
    attach_packages(client, tenant, rows).await
}

async fn attach_packages<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    rows: Vec<Row>,
) -> Result<Vec<PackingList>> {
    let mut lists = Vec::with_capacity(rows.len());
    for row in rows {
        lists.push(header(&row)?);
    }
    if lists.is_empty() {
        return Ok(lists);
    }
    let ids: Vec<i64> = lists.iter().map(|l| l.id).collect();
    let pkgs = load_packages(client, tenant, &ids).await?;
    for list in &mut lists {
        if let Some(p) = pkgs.get(&list.id) {
            list.packages = p.clone();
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
) -> Result<Option<PackingList>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_packing_lists pk \
                 JOIN supply_chain_warehouse_picking_lists p \
                   ON p.id=pk.picking_list_id AND p.company_id=pk.company_id \
                 WHERE pk.tenant_id=$1 AND pk.company_id=$2 AND pk.id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut list = header(&row)?;
    let ids = [id];
    let pkgs = load_packages(client, tenant, &ids).await?;
    if let Some(p) = pkgs.get(&id) {
        list.packages = p.clone();
    }
    if full {
        list.events = load_events(client, tenant, company, id).await?;
    }
    Ok(Some(list))
}

pub(crate) async fn locked(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Option<PackingList>> {
    let Some(row) = tx
        .sql()
        .query_opt(
            &format!(
                "SELECT {HEADER} FROM supply_chain_warehouse_packing_lists pk \
                 JOIN supply_chain_warehouse_picking_lists p \
                   ON p.id=pk.picking_list_id AND p.company_id=pk.company_id \
                 WHERE pk.tenant_id=$1 AND pk.company_id=$2 AND pk.id=$3 FOR UPDATE OF pk"
            ),
            &[&scope.tenant(), &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut list = header(&row)?;
    let ids = [id];
    let pkgs = load_packages(tx.sql(), scope.tenant(), &ids).await?;
    if let Some(p) = pkgs.get(&id) {
        list.packages = p.clone();
    }
    list.events = load_events(tx.sql(), scope.tenant(), company, id).await?;
    Ok(Some(list))
}

pub(crate) async fn load_packages<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<PackingPackage>>> {
    let prows = client
        .query(
            "SELECT id,packing_list_id,package_number,package_type,\
             gross_weight,net_weight,weight_unit,length,width,height,dimension_unit,notes \
             FROM supply_chain_warehouse_packing_packages \
             WHERE tenant_id=$1 AND packing_list_id = ANY($2) \
             ORDER BY packing_list_id, package_number",
            &[&tenant, &ids],
        )
        .await?;
    let lrows = client
        .query(
            "SELECT pl.id,pl.package_id,pl.line_number,pl.picking_list_line_id,\
             pl.picking_allocation_id,l.source_order_line_number,l.product_id,\
             pl.item_ref,pl.description,pl.unit,pl.lot_code,pl.quantity \
             FROM supply_chain_warehouse_packing_package_lines pl \
             JOIN supply_chain_warehouse_picking_list_lines l \
               ON l.id=pl.picking_list_line_id AND l.company_id=pl.company_id \
             WHERE pl.tenant_id=$1 AND pl.packing_list_id = ANY($2) \
             ORDER BY pl.package_id, pl.line_number",
            &[&tenant, &ids],
        )
        .await?;
    let mut lines_by_pkg: HashMap<i64, Vec<PackingPackageLine>> = HashMap::new();
    for row in lrows {
        let pkg_id: i64 = row.try_get("package_id")?;
        lines_by_pkg
            .entry(pkg_id)
            .or_default()
            .push(PackingPackageLine {
                id: row.try_get("id")?,
                line_number: row.try_get("line_number")?,
                picking_list_line_id: row.try_get("picking_list_line_id")?,
                picking_allocation_id: row.try_get("picking_allocation_id")?,
                source_order_line_number: row.try_get("source_order_line_number")?,
                product_id: row.try_get("product_id")?,
                item_ref: row.try_get("item_ref")?,
                description: row.try_get("description")?,
                unit: row.try_get("unit")?,
                lot_code: row.try_get("lot_code")?,
                quantity: row.try_get("quantity")?,
            });
    }
    let mut map: HashMap<i64, Vec<PackingPackage>> = HashMap::new();
    for row in prows {
        let id: i64 = row.try_get("id")?;
        let list_id: i64 = row.try_get("packing_list_id")?;
        map.entry(list_id).or_default().push(PackingPackage {
            id,
            package_number: row.try_get("package_number")?,
            package_type: row.try_get("package_type")?,
            gross_weight: row.try_get("gross_weight")?,
            net_weight: row.try_get("net_weight")?,
            weight_unit: row.try_get("weight_unit")?,
            length: row.try_get("length")?,
            width: row.try_get("width")?,
            height: row.try_get("height")?,
            dimension_unit: row.try_get("dimension_unit")?,
            notes: row.try_get("notes")?,
            lines: lines_by_pkg.remove(&id).unwrap_or_default(),
        });
    }
    Ok(map)
}

async fn load_events<C: GenericClient + Sync>(
    client: &C,
    tenant: i64,
    company: i64,
    packing_list_id: i64,
) -> Result<Vec<PackingEvent>> {
    let rows = client
        .query(
            "SELECT id,from_status,to_status,actor_user_id,actor_impersonator_id,\
             reason,occurred_at \
             FROM supply_chain_warehouse_packing_events \
             WHERE tenant_id=$1 AND company_id=$2 AND packing_list_id=$3 \
             ORDER BY id ASC",
            &[&tenant, &company, &packing_list_id],
        )
        .await?;
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        let from_raw: Option<String> = row.try_get("from_status")?;
        let to_raw: String = row.try_get("to_status")?;
        events.push(PackingEvent {
            id: row.try_get("id")?,
            from_status: from_raw
                .as_deref()
                .map(|s| PackingStatus::parse(s).ok_or(Error::Internal))
                .transpose()?,
            to_status: PackingStatus::parse(&to_raw).ok_or(Error::Internal)?,
            actor_user_id: row.try_get("actor_user_id")?,
            actor_impersonator_id: row.try_get("actor_impersonator_id")?,
            reason: row.try_get("reason")?,
            occurred_at: row.try_get("occurred_at")?,
        });
    }
    Ok(events)
}
