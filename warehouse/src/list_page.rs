//! One SQL page plus the count of every match, for the warehouse lists that
//! used to load a silent first 500 rows and page those in memory.
//! The capped `list_*` calls stay for agents.
use crate::display_names::{self, CustomerNames};
use crate::{
    authorize, packing_records, picking_records, records, InTransitLot, PackingList, PackingStatus,
    PickingList, PickingStatus, TransferOrder, TransferStatus, Warehouse, VIEW,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use tokio_postgres::Row;

/// What a list page asks for. `sort` is a column id the page already shows.
#[derive(Clone, Debug)]
pub(crate) struct Browse {
    pub search: String,
    pub sort: String,
    pub descending: bool,
    pub offset: i64,
    pub limit: i64,
}

/// One page of `rows` and how many rows match before the page is cut.
pub(crate) struct Page<T> {
    pub total: i64,
    pub rows: Vec<T>,
}

struct Ask {
    search: String,
    sort: String,
    descending: bool,
    offset: i64,
    limit: i64,
}

fn ask(browse: &Browse) -> Result<Ask> {
    if !(1..=100).contains(&browse.limit) || !(0..=100_000_000).contains(&browse.offset) {
        return Err(Error::Invalid);
    }
    Ok(Ask {
        search: browse
            .search
            .trim()
            .chars()
            .take(80)
            .flat_map(char::to_lowercase)
            .collect(),
        sort: browse.sort.clone(),
        descending: browse.descending,
        offset: browse.offset,
        limit: browse.limit,
    })
}

fn direction(descending: bool) -> &'static str {
    if descending {
        "DESC"
    } else {
        "ASC"
    }
}

fn page_sql(matches: &str, order: &str, limit_at: u8, offset_at: u8) -> String {
    format!(
        "WITH matches AS ({matches}), totals AS (SELECT count(*) AS total FROM matches) \
         SELECT totals.total, page.* FROM totals LEFT JOIN LATERAL ( \
           SELECT * FROM matches ORDER BY {order} \
           LIMIT ${limit_at}::bigint OFFSET least(${offset_at}::bigint, \
             (greatest(totals.total - 1, 0) / greatest(${limit_at}::bigint, 1)) * ${limit_at}::bigint) \
         ) page ON true"
    )
}

fn collect_page<T>(
    rows: &[Row],
    id_column: &str,
    mut one: impl FnMut(&Row) -> Result<T>,
) -> Result<Page<T>> {
    let mut page = Page {
        total: 0,
        rows: Vec::new(),
    };
    for row in rows {
        page.total = row.try_get("total")?;
        if row.try_get::<_, Option<i64>>(id_column)?.is_some() {
            page.rows.push(one(row)?);
        }
    }
    Ok(page)
}

async fn prove(
    client: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    companies: &[i64],
) -> Result<()> {
    for &company in companies {
        authorize(client, scope, company, VIEW).await?;
    }
    Ok(())
}

impl Warehouse {
    pub(crate) async fn page_transfer_orders(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<TransferStatus>,
        browse: &Browse,
    ) -> Result<Page<TransferOrder>> {
        let ask = ask(browse)?;
        if companies.is_empty() {
            return Ok(Page {
                total: 0,
                rows: Vec::new(),
            });
        }
        let client = db.get().await?;
        prove(&**client, scope, companies).await?;
        let dir = direction(ask.descending);
        let order = match ask.sort.as_str() {
            "company" => format!("company_name {dir} NULLS LAST, id DESC"),
            "route" => {
                format!("source_location_code {dir}, destination_location_code {dir}, id DESC")
            }
            "expected" => format!("expected_ship_on {dir} NULLS LAST, id DESC"),
            "lines" => format!("line_count {dir}, id DESC"),
            "in_transit" => format!("transit_qty {dir}, id DESC"),
            "status" => format!("status {dir}, id DESC"),
            _ => format!("transfer_number {dir}, id DESC"),
        };
        let status = status.map(|status| status.as_str().to_owned());
        let header = records::HEADER;
        let sql = page_sql(
            &format!(
                "SELECT {header}, coalesce(c.name, '') AS company_name, \
                 (SELECT count(*) FROM supply_chain_warehouse_transfer_order_lines l \
                    WHERE l.tenant_id=o.tenant_id AND l.transfer_order_id=o.id) AS line_count, \
                 (SELECT coalesce(sum(l.shipped_quantity - l.received_quantity - l.transit_variance_quantity), 0) \
                    FROM supply_chain_warehouse_transfer_order_lines l \
                    WHERE l.tenant_id=o.tenant_id AND l.transfer_order_id=o.id) AS transit_qty \
                 FROM supply_chain_warehouse_transfer_orders o \
                 LEFT JOIN companies c ON c.tenant_id=o.tenant_id AND c.id=o.company_id \
                 WHERE o.tenant_id=$1 AND o.company_id = ANY($2) \
                   AND ($3::text IS NULL OR o.status = $3) \
                   AND ($4 = '' OR strpos(lower('to-' || o.transfer_number::text), $4) > 0 \
                        OR strpos(o.transfer_number::text, $4) > 0 \
                        OR strpos(lower(o.source_location_code), $4) > 0 \
                        OR strpos(lower(o.destination_location_code), $4) > 0 \
                        OR strpos(lower(coalesce(o.in_transit_location_code, '')), $4) > 0 \
                        OR strpos(lower(coalesce(o.reference, '')), $4) > 0)"
            ),
            &order,
            5,
            6,
        );
        let rows = client
            .query(
                &sql,
                &[
                    &scope.tenant(),
                    &companies,
                    &status,
                    &ask.search,
                    &ask.limit,
                    &ask.offset,
                ],
            )
            .await?;
        let mut page = collect_page(&rows, "id", records::header)?;
        records::populate_lines_multi(&**client, scope.tenant(), &mut page.rows).await?;
        Ok(page)
    }

    pub(crate) async fn page_in_transit(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        browse: &Browse,
    ) -> Result<Page<InTransitLot>> {
        let ask = ask(browse)?;
        if companies.is_empty() {
            return Ok(Page {
                total: 0,
                rows: Vec::new(),
            });
        }
        let client = db.get().await?;
        prove(&**client, scope, companies).await?;
        let dir = direction(ask.descending);
        let order = match ask.sort.as_str() {
            "company" => format!("company_name {dir} NULLS LAST, shipment_line_id DESC"),
            "shipment" => format!("shipment_number {dir}, shipment_line_id DESC"),
            "item" => format!("item_ref {dir}, shipment_line_id DESC"),
            "lot" => format!("lot_code {dir} NULLS LAST, shipment_line_id DESC"),
            "route" => format!("in_transit_location_code {dir}, shipment_line_id DESC"),
            "shipped" => format!("shipped_quantity {dir}, shipment_line_id DESC"),
            "received" => format!("received_quantity {dir}, shipment_line_id DESC"),
            "in_transit" => format!("in_transit_quantity {dir}, shipment_line_id DESC"),
            _ => format!("transfer_number {dir}, shipment_line_id DESC"),
        };
        let sql = page_sql(
            "SELECT sl.company_id, sl.transfer_order_id, o.transfer_number, o.status AS order_status, \
             sl.shipment_id, s.shipment_number, sl.id AS shipment_line_id, \
             sl.transfer_order_line_id, ol.line_number AS order_line_number, \
             s.shipped_on::text AS shipped_on, \
             s.source_location_code, s.in_transit_location_code, o.destination_location_code, \
             sl.item_ref, ol.description, sl.unit, sl.lot_code, \
             sl.shipped_quantity, sl.received_quantity, \
             (sl.shipped_quantity - sl.received_quantity - sl.transit_variance_quantity) AS in_transit_quantity, \
             coalesce(c.name, '') AS company_name \
             FROM supply_chain_warehouse_transfer_shipment_lines sl \
             JOIN supply_chain_warehouse_transfer_shipments s \
               ON s.id = sl.shipment_id AND s.company_id = sl.company_id \
             JOIN supply_chain_warehouse_transfer_orders o \
               ON o.id = sl.transfer_order_id AND o.company_id = sl.company_id \
             JOIN supply_chain_warehouse_transfer_order_lines ol \
               ON ol.id = sl.transfer_order_line_id AND ol.company_id = sl.company_id \
             LEFT JOIN companies c ON c.tenant_id = sl.tenant_id AND c.id = sl.company_id \
             WHERE sl.tenant_id=$1 AND sl.company_id = ANY($2) \
               AND sl.shipped_quantity > sl.received_quantity + sl.transit_variance_quantity \
               AND ($3 = '' OR strpos(lower('to-' || o.transfer_number::text), $3) > 0 \
                    OR strpos(o.transfer_number::text, $3) > 0 \
                    OR strpos(lower(sl.item_ref), $3) > 0 \
                    OR strpos(lower(coalesce(sl.lot_code, '')), $3) > 0 \
                    OR strpos(lower(s.source_location_code), $3) > 0 \
                    OR strpos(lower(s.in_transit_location_code), $3) > 0 \
                    OR strpos(lower(o.destination_location_code), $3) > 0)",
            &order,
            4,
            5,
        );
        let rows = client
            .query(
                &sql,
                &[
                    &scope.tenant(),
                    &companies,
                    &ask.search,
                    &ask.limit,
                    &ask.offset,
                ],
            )
            .await?;
        collect_page(&rows, "shipment_line_id", read_lot)
    }

    pub(crate) async fn page_picking_lists(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<PickingStatus>,
        locations: &Value,
        browse: &Browse,
    ) -> Result<Page<PickingList>> {
        let ask = ask(browse)?;
        if companies.is_empty() {
            return Ok(Page {
                total: 0,
                rows: Vec::new(),
            });
        }
        let client = db.get().await?;
        prove(&**client, scope, companies).await?;
        let customers = if ask.search.is_empty() {
            Value::Array(Vec::new())
        } else {
            customer_labels(
                self,
                client,
                scope,
                companies,
                "supply_chain_warehouse_picking_lists",
            )
            .await?
        };
        let dir = direction(ask.descending);
        let order = match ask.sort.as_str() {
            "company" => format!("company_name {dir} NULLS LAST, id DESC"),
            "warehouse" => format!("warehouse_label {dir}, id DESC"),
            "sales_order" => format!("sales_order_number {dir} NULLS LAST, id DESC"),
            "lines" => format!("line_count {dir}, id DESC"),
            "progress" => format!("picked_lines {dir}, id DESC"),
            "status" => format!("status {dir}, id DESC"),
            _ => format!("picking_number {dir}, id DESC"),
        };
        let status = status.map(|status| status.as_str().to_owned());
        let header = picking_records::HEADER;
        let sql = page_sql(
            &format!(
                "SELECT {header}, coalesce(c.name, '') AS company_name, \
                 coalesce(loc.label, p.warehouse_location_code) AS warehouse_label, \
                 (SELECT count(*) FROM supply_chain_warehouse_picking_list_lines l \
                    WHERE l.tenant_id=p.tenant_id AND l.picking_list_id=p.id) AS line_count, \
                 (SELECT count(*) FROM supply_chain_warehouse_picking_list_lines l \
                    WHERE l.tenant_id=p.tenant_id AND l.picking_list_id=p.id AND l.picked_quantity=l.requested_quantity) AS picked_lines \
                 FROM supply_chain_warehouse_picking_lists p \
                 LEFT JOIN companies c ON c.tenant_id=p.tenant_id AND c.id=p.company_id \
                 LEFT JOIN jsonb_to_recordset($5) AS loc(company bigint, code text, label text) \
                   ON loc.company=p.company_id AND upper(loc.code)=upper(p.warehouse_location_code) \
                 LEFT JOIN jsonb_to_recordset($6) AS cust(kind text, party bigint, code text, label text) \
                   ON cust.kind=coalesce(p.customer_kind, '') AND cust.party=coalesce(p.customer_id, 0) \
                  AND cust.code=coalesce(p.customer_code, '') \
                 WHERE p.tenant_id=$1 AND p.company_id = ANY($2) \
                   AND ($3::text IS NULL OR p.status=$3) \
                   AND ($4 = '' OR strpos(lower('pkl-' || p.picking_number::text), $4) > 0 \
                        OR strpos(lower(p.warehouse_location_code), $4) > 0 \
                        OR strpos(lower(coalesce(loc.label, '')), $4) > 0 \
                        OR strpos(lower(coalesce(p.sales_order_number, '')), $4) > 0 \
                        OR strpos(lower(coalesce(cust.label, '')), $4) > 0 \
                        OR strpos(lower(coalesce(p.customer_code, '')), $4) > 0)"
            ),
            &order,
            7,
            8,
        );
        let rows = client
            .query(
                &sql,
                &[
                    &scope.tenant(),
                    &companies,
                    &status,
                    &ask.search,
                    locations,
                    &customers,
                    &ask.limit,
                    &ask.offset,
                ],
            )
            .await?;
        let mut page = collect_page(&rows, "id", picking_records::header)?;
        let ids: Vec<i64> = page.rows.iter().map(|list| list.id).collect();
        let lines = picking_records::load_lines(&**client, scope.tenant(), &ids).await?;
        for list in &mut page.rows {
            if let Some(found) = lines.get(&list.id) {
                list.lines = found.clone();
            }
        }
        Ok(page)
    }

    pub(crate) async fn page_packing_lists(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<PackingStatus>,
        locations: &Value,
        browse: &Browse,
    ) -> Result<Page<PackingList>> {
        let ask = ask(browse)?;
        if companies.is_empty() {
            return Ok(Page {
                total: 0,
                rows: Vec::new(),
            });
        }
        let client = db.get().await?;
        prove(&**client, scope, companies).await?;
        let customers = if ask.search.is_empty() && ask.sort != "customer" {
            Value::Array(Vec::new())
        } else {
            customer_labels(
                self,
                client,
                scope,
                companies,
                "supply_chain_warehouse_packing_lists",
            )
            .await?
        };
        let dir = direction(ask.descending);
        let order = match ask.sort.as_str() {
            "company" => format!("company_name {dir} NULLS LAST, id DESC"),
            "customer" => format!("customer_label {dir} NULLS LAST, id DESC"),
            "picking" => format!("picking_number {dir}, id DESC"),
            "warehouse" => format!("warehouse_label {dir}, id DESC"),
            "sales_order" => format!("sales_order_number {dir} NULLS LAST, id DESC"),
            "reference" => format!("reference {dir} NULLS LAST, id DESC"),
            "ship_to" => format!("ship_to {dir} NULLS LAST, id DESC"),
            "quantity" => format!("packed_qty {dir}, id DESC"),
            "packages" => format!("package_count {dir}, id DESC"),
            "status" => format!("status {dir}, id DESC"),
            _ => format!("packing_number {dir}, id DESC"),
        };
        let status = status.map(|status| status.as_str().to_owned());
        let header = packing_records::HEADER;
        let sql = page_sql(
            &format!(
                "SELECT {header}, coalesce(c.name, '') AS company_name, \
                 coalesce(loc.label, pk.warehouse_location_code) AS warehouse_label, \
                 coalesce(nullif(cust.label, ''), pk.customer_code, '') AS customer_label, \
                 (SELECT count(*) FROM supply_chain_warehouse_packing_packages g \
                    WHERE g.tenant_id=pk.tenant_id AND g.packing_list_id=pk.id) AS package_count, \
                 (SELECT coalesce(sum(l.quantity), 0) FROM supply_chain_warehouse_packing_package_lines l \
                    WHERE l.tenant_id=pk.tenant_id AND l.packing_list_id=pk.id) AS packed_qty \
                 FROM supply_chain_warehouse_packing_lists pk \
                 JOIN supply_chain_warehouse_picking_lists p \
                   ON p.id=pk.picking_list_id AND p.company_id=pk.company_id \
                 LEFT JOIN companies c ON c.tenant_id=pk.tenant_id AND c.id=pk.company_id \
                 LEFT JOIN jsonb_to_recordset($5) AS loc(company bigint, code text, label text) \
                   ON loc.company=pk.company_id AND upper(loc.code)=upper(pk.warehouse_location_code) \
                 LEFT JOIN jsonb_to_recordset($6) AS cust(kind text, party bigint, code text, label text) \
                   ON cust.kind=coalesce(pk.customer_kind, '') AND cust.party=coalesce(pk.customer_id, 0) \
                  AND cust.code=coalesce(pk.customer_code, '') \
                 WHERE pk.tenant_id=$1 AND pk.company_id = ANY($2) \
                   AND ($3::text IS NULL OR pk.status=$3) \
                   AND ($4 = '' OR strpos(lower('pkg-' || pk.packing_number::text), $4) > 0 \
                        OR strpos(lower('pkl-' || p.picking_number::text), $4) > 0 \
                        OR strpos(lower(pk.warehouse_location_code), $4) > 0 \
                        OR strpos(lower(coalesce(loc.label, '')), $4) > 0 \
                        OR strpos(lower(coalesce(pk.sales_order_number, '')), $4) > 0 \
                        OR strpos(lower(coalesce(cust.label, '')), $4) > 0 \
                        OR strpos(lower(coalesce(pk.customer_code, '')), $4) > 0 \
                        OR strpos(lower(coalesce(pk.reference, '')), $4) > 0 \
                        OR strpos(lower(coalesce(pk.ship_to, '')), $4) > 0)"
            ),
            &order,
            7,
            8,
        );
        let rows = client
            .query(
                &sql,
                &[
                    &scope.tenant(),
                    &companies,
                    &status,
                    &ask.search,
                    locations,
                    &customers,
                    &ask.limit,
                    &ask.offset,
                ],
            )
            .await?;
        let mut page = collect_page(&rows, "id", packing_records::header)?;
        let ids: Vec<i64> = page.rows.iter().map(|list| list.id).collect();
        let packages = packing_records::load_packages(&**client, scope.tenant(), &ids).await?;
        for list in &mut page.rows {
            if let Some(found) = packages.get(&list.id) {
                list.packages = found.clone();
            }
        }
        Ok(page)
    }
}

fn read_lot(row: &Row) -> Result<InTransitLot> {
    let status_raw: String = row.try_get("order_status")?;
    Ok(InTransitLot {
        company_id: row.try_get("company_id")?,
        transfer_order_id: row.try_get("transfer_order_id")?,
        transfer_number: row.try_get("transfer_number")?,
        order_status: TransferStatus::parse(&status_raw).ok_or(Error::Internal)?,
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
}

async fn customer_labels(
    warehouse: &Warehouse,
    client: &tokio_postgres::Client,
    scope: &Scope,
    companies: &[i64],
    table: &'static str,
) -> Result<Value> {
    let sql = format!(
        "SELECT DISTINCT coalesce(customer_kind, ''), coalesce(customer_id, 0), \
                coalesce(customer_code, '') \
         FROM {table} \
         WHERE tenant_id=$1 AND company_id = ANY($2)"
    );
    let found = client.query(&sql, &[&scope.tenant(), &companies]).await?;
    let owned: Vec<(String, i64, String)> = found
        .iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect::<Result<_>>()?;
    let refs: Vec<(Option<&str>, Option<i64>, Option<&str>)> = owned
        .iter()
        .map(|(kind, id, code)| {
            (
                Some(kind.as_str()).filter(|kind| !kind.is_empty()),
                (*id > 0).then_some(*id),
                Some(code.as_str()).filter(|code| !code.is_empty()),
            )
        })
        .collect();
    let names: CustomerNames =
        display_names::resolve_customers_on(warehouse.parties(), client, scope, &refs).await?;
    Ok(Value::Array(
        owned
            .iter()
            .map(|(kind, id, code)| {
                let label = names
                    .display(
                        Some(kind.as_str()).filter(|kind| !kind.is_empty()),
                        (*id > 0).then_some(*id),
                        Some(code.as_str()).filter(|code| !code.is_empty()),
                    )
                    .unwrap_or("");
                json!({"kind": kind, "party": id, "code": code, "label": label})
            })
            .collect(),
    ))
}
