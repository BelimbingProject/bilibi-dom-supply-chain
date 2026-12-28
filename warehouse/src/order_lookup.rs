//! Open orders for the picking page. Count and sort over the full selection,
//! returning only the displayed summaries. Picking still reloads actual lines.
use crate::{authorize, display_names, Warehouse, VIEW};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{ListState, SortDir};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tokio_postgres::Client;

#[derive(Default)]
pub(crate) struct OrderPage {
    pub total: u64,
    pub rows: Vec<OpenOrder>,
    pub lists_count: usize,
}

pub(crate) struct OpenOrder {
    pub id: i64,
    pub company_id: i64,
    pub sales_order_id: i64,
    pub sales_order_number: String,
    pub customer_kind: Option<String>,
    pub customer_id: Option<i64>,
    pub customer_code: Option<String>,
    pub lines: i64,
    pub open_qty: Decimal,
}

impl Warehouse {
    /// Companies are in display-name order. None requests just the tab count.
    pub(crate) async fn order_page(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        list: Option<&ListState>,
    ) -> Result<OrderPage> {
        if companies.is_empty() {
            return Ok(OrderPage::default());
        }
        let client = db.get().await?;
        for &company in companies {
            authorize(&**client, scope, company, VIEW).await?;
        }
        let tenant = scope.tenant();
        let search = list.map_or("", |l| l.search.trim());
        let column = list.and_then(|l| l.sort_by.as_deref());
        let sort = match column {
            Some("order") => "sales_order_number",
            Some("company") => "array_position($2, company_id)",
            Some("customer") => "customer",
            Some("lines") => "line_count",
            Some("open_qty") => "open_qty",
            _ => "id",
        };
        let direction = if list.and_then(|l| l.sort_dir) == Some(SortDir::Asc) {
            "ASC"
        } else {
            "DESC"
        };
        let labels = if !search.is_empty() || column == Some("customer") {
            self.order_customers(&**client, scope, companies).await?
        } else {
            Value::Array(Vec::new())
        };
        let limit = list.map_or(0, |l| i64::try_from(l.page_size).unwrap_or(i64::MAX));
        let offset = list.map_or(0, |l| i64::try_from(l.offset()).unwrap_or(i64::MAX));
        // Mirror open_quantity: each line can contribute at most its own
        // unallocated quantity. A short pick releases that quantity.
        let sql = format!(
            "WITH allocated AS (
                SELECT p.company_id, p.sales_order_id, pl.source_order_line_number,
                       sum(pl.requested_quantity - pl.short_quantity) AS qty
                FROM supply_chain_warehouse_picking_lists p
                JOIN supply_chain_warehouse_picking_list_lines pl
                  ON pl.picking_list_id=p.id AND pl.company_id=p.company_id
                WHERE p.tenant_id=$1 AND p.company_id=ANY($2) AND p.status <> 'cancelled'
                  AND p.sales_order_id IS NOT NULL
                GROUP BY 1,2,3
             ), balances AS (
                SELECT l.warehouse_sales_order_id, count(*) AS line_count,
                       sum(greatest(l.ordered_quantity - coalesce(a.qty,0),0)) AS open_qty
                FROM supply_chain_warehouse_sales_order_lines l
                LEFT JOIN allocated a ON a.company_id=l.company_id AND a.sales_order_id=l.sales_order_id
                  AND a.source_order_line_number=l.line_number
                WHERE l.tenant_id=$1 AND l.company_id=ANY($2)
                GROUP BY 1
             ), matches AS (
                SELECT o.id, o.company_id, o.sales_order_id, o.sales_order_number,
                       o.customer_kind, o.customer_id, o.customer_code, b.line_count, b.open_qty,
                       coalesce(c.label,o.customer_code,'—') AS customer
                FROM supply_chain_warehouse_sales_orders o
                JOIN balances b ON b.warehouse_sales_order_id=o.id
                LEFT JOIN jsonb_to_recordset($3) AS c(kind text, party bigint, code text, label text)
                  ON c.kind=coalesce(o.customer_kind,'') AND c.party=coalesce(o.customer_id,0)
                  AND c.code=coalesce(o.customer_code,'')
                WHERE o.tenant_id=$1 AND o.company_id=ANY($2) AND o.status='confirmed'
                  AND b.open_qty > 0 AND ($4='' OR strpos(lower(o.sales_order_number),lower($4))>0
                    OR strpos(lower(o.customer_code),lower($4))>0 OR strpos(lower(c.label),lower($4))>0)
             ), totals AS (SELECT count(*) AS total FROM matches)
             SELECT totals.total, page.*,
                    CASE WHEN $5::bigint>0 THEN (SELECT count(*) FROM supply_chain_warehouse_picking_lists
                      WHERE tenant_id=$1 AND company_id=ANY($2)) ELSE 0 END AS lists_count
             FROM totals LEFT JOIN LATERAL (
                SELECT * FROM matches ORDER BY {sort} {direction}, id DESC
                LIMIT $5::bigint OFFSET least($6::bigint, (greatest(totals.total-1,0)/greatest($5::bigint,1))*$5)
             ) page ON true"
        );
        let rows = client
            .query(
                &sql,
                &[&tenant, &companies, &labels, &search, &limit, &offset],
            )
            .await?;
        let mut result = OrderPage::default();
        for row in rows {
            result.total = u64::try_from(row.try_get::<_, i64>("total")?.max(0)).unwrap_or(0);
            result.lists_count =
                usize::try_from(row.try_get::<_, i64>("lists_count")?.max(0)).unwrap_or(0);
            if let Some(id) = row.try_get("id")? {
                result.rows.push(OpenOrder {
                    id,
                    company_id: row.try_get("company_id")?,
                    sales_order_id: row.try_get("sales_order_id")?,
                    sales_order_number: row.try_get("sales_order_number")?,
                    customer_kind: row.try_get("customer_kind")?,
                    customer_id: row.try_get("customer_id")?,
                    customer_code: row.try_get("customer_code")?,
                    lines: row.try_get("line_count")?,
                    open_qty: row.try_get("open_qty")?,
                });
            }
        }
        Ok(result)
    }

    // Only Core can resolve display names. Send one label per distinct
    // reference back to the query, never one lookup per matching order.
    async fn order_customers(
        &self,
        client: &Client,
        scope: &Scope,
        companies: &[i64],
    ) -> Result<Value> {
        let rows = client
            .query(
                "SELECT DISTINCT coalesce(customer_kind,''), coalesce(customer_id,0),
                             coalesce(customer_code,'')
             FROM supply_chain_warehouse_sales_orders
             WHERE tenant_id=$1 AND company_id=ANY($2) AND status='confirmed'",
                &[&scope.tenant(), &companies],
            )
            .await?;
        let refs = rows
            .iter()
            .map(|r| Ok((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?)))
            .collect::<Result<Vec<_>>>()?;
        let names =
            display_names::resolve_customers_on(&self.parties, client, scope, &refs).await?;
        Ok(Value::Array(refs.into_iter().map(|(kind,party,code)| {
            json!({"kind":kind,"party":party,"code":code,"label":names.display(kind,party,code)})
        }).collect()))
    }
}
