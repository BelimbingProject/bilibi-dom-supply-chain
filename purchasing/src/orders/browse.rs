//! Paged, searchable and receivable purchase-order reads. A child of `orders`
//! so it shares that module's projection columns, row mapping and line loader.
use super::{complete, from_row, status, COLUMNS};
use crate::{Order, OrderDelivery, OrderStatus};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use std::collections::HashMap;
use tokio_postgres::GenericClient;

fn order_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "reference" => "COALESCE(NULLIF(o.reference, ''), o.opening_reference)",
        "supplier" => "s.name",
        "lines" => "(SELECT count(*) FROM supply_chain_purchasing_order_lines l WHERE l.order_id=o.id AND l.tenant_id=o.tenant_id AND l.superseded_by_amendment_id IS NULL)",
        "total" => return crate::browse::order_sql(
            &crate::money::order_total_sql(), browse.descending, "o.id DESC",
        ),
        "expected" => "o.expected_on",
        "next_due" => "due.next_due",
        "status" => "o.status",
        _ => "o.order_number",
    };
    crate::browse::order_sql(expr, browse.descending, "o.id DESC")
}

/// The public dated browse can specify a cutoff. Live lists compare
/// against each buying company's own day, including across companies.
#[derive(Clone, Copy)]
pub enum DeliveryFilter {
    All,
    Overdue,
    Before(jiff::civil::Date),
}

pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    status: Option<OrderStatus>,
    filter: DeliveryFilter,
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<OrderDelivery>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let status = status.map(OrderStatus::as_str);
    let overdue_only = !matches!(filter, DeliveryFilter::All);
    let cutoff = match filter {
        DeliveryFilter::Before(date) => Some(date.to_string()),
        _ => None,
    };
    let days = "WITH days AS MATERIALIZED (
        SELECT company_id, COALESCE($5::text::date,base_company_today($1,company_id)) AS today
        FROM (SELECT DISTINCT unnest($2::bigint[]) AS company_id) companies
    )";
    let from = r#"FROM supply_chain_purchasing_orders o
        JOIN days ON days.company_id=o.company_id
        JOIN supply_chain_purchasing_suppliers s
          ON s.id=o.supplier_id AND s.company_id=o.company_id AND s.tenant_id=o.tenant_id
        LEFT JOIN companies c ON c.tenant_id=o.tenant_id AND c.id=o.company_id
        CROSS JOIN LATERAL (
          SELECT min(d) AS next_due, count(DISTINCT d) AS distinct_dates,
                 count(*) - count(d) AS missing_dates,
                 count(*) FILTER (WHERE o.status IN ('sent','partially_received')
                    AND d < days.today) AS overdue_lines
          FROM (
            SELECT COALESCE(l.confirmed_on,l.requested_on,o.expected_on) AS d
            FROM supply_chain_purchasing_order_lines l
            WHERE l.tenant_id=o.tenant_id AND l.company_id=o.company_id AND l.order_id=o.id
              AND l.superseded_by_amendment_id IS NULL AND l.quantity > l.received_quantity
              AND NOT o.opening AND o.status NOT IN ('closed','cancelled')
          ) outstanding
        ) due
        WHERE o.tenant_id=$1 AND o.company_id = ANY($2) AND o.company_id > 0
          AND ($3::text IS NULL OR o.status=$3)
          AND ($4::text IS NULL OR o.order_number::text ILIKE $4 ESCAPE '\'
               OR COALESCE(o.reference, '') ILIKE $4 ESCAPE '\'
               OR COALESCE(o.opening_reference, '') ILIKE $4 ESCAPE '\'
               OR s.name ILIKE $4 ESCAPE '\'
               OR s.code ILIKE $4 ESCAPE '\')
          AND (NOT $6::bool OR due.overdue_lines > 0)"#;
    let columns = crate::browse::qualify(COLUMNS, "o");
    let rows = client
        .query(
            &format!(
                "{days} SELECT {columns},count(*) OVER () AS matches,to_char(due.next_due,'YYYY-MM-DD') AS next_due,
                 due.distinct_dates,due.missing_dates,due.overdue_lines
                 {from} ORDER BY {} LIMIT $7 OFFSET $8",
                order_sort(browse)
            ),
            &[
                &scope.tenant(),
                &companies,
                &status,
                &pattern,
                &cutoff, &overdue_only,
                &limit,
                &offset,
            ],
        )
        .await?;
    let total = match rows.first() {
        Some(row) => row.try_get("matches")?,
        None if offset == 0 => 0,
        None => client
            .query_one(
                &format!("{days} SELECT COUNT(*)::bigint {from}"),
                &[
                    &scope.tenant(),
                    &companies,
                    &status,
                    &pattern,
                    &cutoff,
                    &overdue_only,
                ],
            )
            .await?
            .get(0),
    };
    let mut grouped: HashMap<i64, Vec<Order>> = HashMap::new();
    for row in &rows {
        let order = from_row(row)?;
        grouped.entry(order.company_id).or_default().push(order);
    }
    let mut by_id = HashMap::new();
    for (company, mut group) in grouped {
        complete(client, scope, company, &mut group).await?;
        for order in group {
            by_id.insert(order.id, order);
        }
    }
    Ok(crate::ListPage {
        rows: rows
            .iter()
            .map(|row| {
                Ok(OrderDelivery {
                    order: by_id
                        .remove(&row.try_get::<_, i64>(0)?)
                        .ok_or(Error::Internal)?,
                    next_due: row.try_get("next_due")?,
                    distinct_dates: row.try_get("distinct_dates")?,
                    missing_dates: row.try_get("missing_dates")?,
                    overdue_lines: row.try_get("overdue_lines")?,
                })
            })
            .collect::<Result<_>>()?,
        total,
    })
}

/// Opening orders take no normal goods receipt. Order numbers are local to
/// each company, so use the order id for the default cross-company chronology.
pub(crate) async fn receivable(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<crate::ReceivableOrder>> {
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let sort = match browse.sort.as_str() {
        "company" | "number" | "reference" | "supplier" | "status" => order_sort(browse),
        _ => "o.id DESC".into(),
    };
    let from = r#"FROM supply_chain_purchasing_orders o
        JOIN supply_chain_purchasing_suppliers s
          ON s.id=o.supplier_id AND s.company_id=o.company_id AND s.tenant_id=o.tenant_id
        JOIN companies c ON c.tenant_id=o.tenant_id AND c.id=o.company_id
        WHERE o.tenant_id=$1 AND o.company_id = ANY($2)
          AND o.status IN ('sent','partially_received') AND NOT o.opening
          AND ($3::text IS NULL OR o.order_number::text ILIKE $3 ESCAPE '\'
               OR COALESCE(o.reference, '') ILIKE $3 ESCAPE '\'
               OR s.name ILIKE $3 ESCAPE '\'
               OR s.code ILIKE $3 ESCAPE '\')"#;
    let rows = client
        .query(
            &format!(
                "SELECT o.id, o.company_id, o.order_number, o.reference, o.status, s.name,
                      count(*) OVER () AS matches {from} ORDER BY {sort} LIMIT $4 OFFSET $5"
            ),
            &[&scope.tenant(), &companies, &pattern, &limit, &offset],
        )
        .await?;
    let total = match rows.first() {
        Some(row) => row.try_get("matches")?,
        None if offset == 0 => 0,
        None => client
            .query_one(
                &format!("SELECT count(*) {from}"),
                &[&scope.tenant(), &companies, &pattern],
            )
            .await?
            .try_get(0)?,
    };
    let rows = rows
        .iter()
        .map(|row| {
            Ok(crate::ReceivableOrder {
                id: row.try_get(0)?,
                company_id: row.try_get(1)?,
                order_number: row.try_get(2)?,
                reference: row.try_get(3)?,
                status: status(row.try_get(4)?)?,
                supplier_name: row.try_get(5)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(crate::ListPage { rows, total })
}

pub(crate) struct LinkedOrder {
    pub id: i64,
    pub number: i64,
    pub status: OrderStatus,
}

/// Look up only the requests on this page. A requests-only reader cannot
/// infer supplier activity at a different desk.
pub(crate) async fn for_requests(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    requests: &[i64],
) -> Result<HashMap<i64, Vec<LinkedOrder>>> {
    let mut links = HashMap::new();
    if companies.is_empty() || requests.is_empty() {
        return Ok(links);
    }
    crate::prove_companies(client, scope, companies, crate::VIEW).await?;
    for row in client.query(
        "SELECT purchase_request_id, id, order_number, status FROM supply_chain_purchasing_orders
         WHERE tenant_id=$1 AND company_id=ANY($2) AND purchase_request_id=ANY($3)
         ORDER BY purchase_request_id, order_number DESC",
        &[&scope.tenant(),&companies,&requests],
    ).await? {
        links.entry(row.try_get(0)?).or_insert_with(Vec::new).push(LinkedOrder {
            id:row.try_get(1)?, number:row.try_get(2)?, status:status(row.try_get(3)?)?,
        });
    }
    Ok(links)
}
