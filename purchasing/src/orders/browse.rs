//! Paged, searchable and receivable purchase-order reads. A child of `orders`
//! so it shares that module's projection columns, row mapping and line loader.
use super::{complete, from_row, status, COLUMNS};
use crate::{Order, OrderStatus};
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
        "total" => "COALESCE((SELECT k.total FROM supply_chain_purchasing_order_kept_totals k WHERE k.tenant_id=o.tenant_id AND k.order_id=o.id AND o.status<>'draft' AND o.submitted_at IS NOT DISTINCT FROM k.submitted_at), (SELECT COALESCE(SUM(l.quantity * l.unit_price + l.quantity * l.unit_price * COALESCE(l.tax_rate, 0) * 0.01), 0) FROM supply_chain_purchasing_order_lines l WHERE l.order_id=o.id AND l.tenant_id=o.tenant_id AND l.superseded_by_amendment_id IS NULL))",
        "expected" => "o.expected_on",
        "status" => "o.status",
        _ => "o.order_number",
    };
    crate::browse::order_sql(expr, browse.descending, "o.id DESC")
}

/// One page of orders in `companies`, plus the count of every match. When
/// `overdue_before` is `Some(date)`, keeps only open-delivery orders (`sent`
/// or `partially_received`) whose `expected_on` is strictly before `date`.
/// `approver` keeps the submitted orders someone other than them submitted.
pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    status: Option<OrderStatus>,
    overdue_before: Option<jiff::civil::Date>,
    approver: Option<i64>,
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<Order>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let status = status.map(OrderStatus::as_str);
    let overdue_before = overdue_before.map(|date| date.to_string());
    let from = r#"FROM supply_chain_purchasing_orders o
        JOIN supply_chain_purchasing_suppliers s
          ON s.id=o.supplier_id AND s.company_id=o.company_id AND s.tenant_id=o.tenant_id
        LEFT JOIN companies c ON c.tenant_id=o.tenant_id AND c.id=o.company_id
        WHERE o.tenant_id=$1 AND o.company_id = ANY($2) AND o.company_id > 0
          AND ($3::text IS NULL OR o.status=$3)
          AND ($4::text IS NULL OR o.order_number::text ILIKE $4 ESCAPE '\'
               OR COALESCE(o.reference, '') ILIKE $4 ESCAPE '\'
               OR COALESCE(o.opening_reference, '') ILIKE $4 ESCAPE '\'
               OR s.name ILIKE $4 ESCAPE '\'
               OR s.code ILIKE $4 ESCAPE '\')
          AND ($5::text IS NULL
               OR (o.status IN ('sent', 'partially_received')
                   AND NOT o.opening
                   AND o.expected_on IS NOT NULL
                   AND o.expected_on < $5::text::date))
          AND ($6::bigint IS NULL
               OR (o.status='submitted' AND o.submitted_by_user_id<>$6))"#;
    let total: i64 = client
        .query_one(
            &format!("SELECT COUNT(*)::bigint {from}"),
            &[
                &scope.tenant(),
                &companies,
                &status,
                &pattern,
                &overdue_before,
                &approver,
            ],
        )
        .await?
        .get(0);
    let columns = crate::browse::qualify(COLUMNS, "o");
    let rows = client
        .query(
            &format!(
                "SELECT {columns} {from} ORDER BY {} LIMIT $7 OFFSET $8",
                order_sort(browse)
            ),
            &[
                &scope.tenant(),
                &companies,
                &status,
                &pattern,
                &overdue_before,
                &approver,
                &limit,
                &offset,
            ],
        )
        .await?;
    let mut sequence = Vec::new();
    let mut grouped: HashMap<i64, Vec<Order>> = HashMap::new();
    for row in &rows {
        let order = from_row(row)?;
        sequence.push(order.id);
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
        rows: sequence
            .into_iter()
            .filter_map(|id| by_id.remove(&id))
            .collect(),
        total,
    })
}

/// Sent and partially received orders, newest number first, at most `limit`.
/// Opening orders are left out: they take no normal goods receipt.
pub(crate) async fn receivable(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    pattern: &Option<String>,
    limit: i64,
) -> Result<Vec<crate::ReceivableOrder>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let rows = client
        .query(
            r#"SELECT o.id, o.company_id, o.order_number, o.reference, o.status, s.name
               FROM supply_chain_purchasing_orders o
               JOIN supply_chain_purchasing_suppliers s
                 ON s.id=o.supplier_id AND s.company_id=o.company_id AND s.tenant_id=o.tenant_id
               WHERE o.tenant_id=$1 AND o.company_id = ANY($2) AND o.company_id > 0
                 AND o.status = ANY($3) AND NOT o.opening
                 AND ($4::text IS NULL OR o.order_number::text ILIKE $4 ESCAPE '\'
                      OR COALESCE(o.reference, '') ILIKE $4 ESCAPE '\'
                      OR s.name ILIKE $4 ESCAPE '\'
                      OR s.code ILIKE $4 ESCAPE '\')
               ORDER BY o.order_number DESC
               LIMIT $5"#,
            &[
                &scope.tenant(),
                &companies,
                &vec!["sent", "partially_received"],
                pattern,
                &limit,
            ],
        )
        .await?;
    rows.iter()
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
        .collect()
}
