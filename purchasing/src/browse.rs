//! Search, sort and page reads for the purchasing lists. The older `list_*`
//! calls stay capped for agents. These reads authorize the same view
//! capability and return one page plus the count of every match.
use crate::{
    delivery, money, orders, prices, requests, returns, suppliers, DeliveryNotice, GoodsReturn,
    Order, OrderStatus, PriceAgreement, Purchasing, Request, RequestStatus, APPROVE_ORDERS,
    APPROVE_REQUESTS, VIEW,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use std::collections::{BTreeSet, HashMap};
use tokio_postgres::GenericClient;

/// What a list page asks for. `sort` is a column id the page already shows.
/// The SQL accepts only its own whitelist for that id.
#[derive(Clone, Debug)]
pub struct ListBrowse {
    pub search: String,
    pub sort: String,
    pub descending: bool,
    pub offset: i64,
    pub limit: i64,
}

/// One page of `rows` and how many rows match before the page is cut.
#[derive(Clone, Debug)]
pub struct ListPage<T> {
    pub rows: Vec<T>,
    pub total: i64,
}

/// A sent or partially received order the receive form can pick. It carries
/// no lines; the chosen order is loaded on its own.
#[derive(Clone, Debug)]
pub struct ReceivableOrder {
    pub id: i64,
    pub company_id: i64,
    pub order_number: i64,
    pub reference: Option<String>,
    pub status: OrderStatus,
    pub supplier_name: String,
}

/// Validates `browse` bounds (limit 1 to 100, offset 0 to 100,000,000) and
/// returns the escaped `ILIKE` search pattern, offset and limit.
pub fn browse_bounds(browse: &ListBrowse) -> Result<(Option<String>, i64, i64)> {
    prepare(browse)
}

pub(crate) fn prepare(browse: &ListBrowse) -> Result<(Option<String>, i64, i64)> {
    if !(1..=100).contains(&browse.limit) || !(0..=100_000_000).contains(&browse.offset) {
        return Err(Error::Invalid);
    }
    Ok((like_pattern(&browse.search), browse.offset, browse.limit))
}

/// `ILIKE` pattern, or `None` when the search is blank. `\`, `%` and `_` are
/// escaped and the text is capped at 80 characters.
pub(crate) fn like_pattern(search: &str) -> Option<String> {
    let trimmed = search.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut escaped = String::new();
    for ch in trimmed.chars().take(80) {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    Some(format!("%{escaped}%"))
}

pub(crate) fn order_sql(expr: &str, descending: bool, tie: &str) -> String {
    format!(
        "{expr} {} NULLS LAST, {tie}",
        if descending { "DESC" } else { "ASC" }
    )
}

/// Qualifies every unqualified column in a comma-separated SQL projection list
/// with `alias.` so a joined browse query reuses the table's single `COLUMNS`.
pub(crate) fn qualify(columns: &str, alias: &str) -> String {
    let mut out = String::with_capacity(columns.len() + 64);
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = columns.as_bytes();
    for i in 0..=bytes.len() {
        if i < bytes.len() {
            match bytes[i] {
                b'(' => {
                    depth += 1;
                    continue;
                }
                b')' => {
                    depth = depth.saturating_sub(1);
                    continue;
                }
                b',' if depth == 0 => {}
                _ => continue,
            }
        }
        let item = columns[start..i].trim();
        if !out.is_empty() {
            out.push(',');
        }
        if let Some(open) = item.find('(') {
            out.push_str(&item[..=open]);
            out.push_str(alias);
            out.push('.');
            out.push_str(item[open + 1..].trim_start());
        } else {
            out.push_str(alias);
            out.push('.');
            out.push_str(item);
        }
        start = i + 1;
    }
    out
}

/// Every id in `companies` is an operating company where `scope` holds `key`.
/// One batch, not one proof per company. A refused id is proved on its own
/// so the denial stays audited.
pub(crate) async fn prove_companies(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    key: &str,
) -> Result<()> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let reached = bilibi_company::work_companies(client, scope, &[key]).await?;
    let held: BTreeSet<i64> = reached.iter().map(|company| company.id.get()).collect();
    if let Some(missing) = companies
        .iter()
        .copied()
        .find(|company| !held.contains(company))
    {
        return crate::authorize(client, scope, missing, key).await;
    }
    Ok(())
}

/// The ones among `companies` whose documents `scope` may read and approve.
async fn approvable(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    capability: &str,
) -> Result<Vec<i64>> {
    Ok(crate::approvals::companies(client, scope, capability)
        .await?
        .into_iter()
        .map(|company| company.id.get())
        .filter(|id| companies.contains(id))
        .collect())
}

const PRICE_COLUMNS: &str = "p.id,p.supplier_id,p.external_item_ref,p.currency_code,p.min_quantity,p.unit_price,p.effective_on::text,p.effective_until::text,p.active,p.inserted_at,p.updated_at,p.company_id,p.max_quantity";

fn price_sort(browse: &ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "item" => "p.external_item_ref",
        "currency" => "p.currency_code",
        "minimum" => "p.min_quantity",
        "maximum" => "p.max_quantity",
        "price" => "p.unit_price",
        "from" => "p.effective_on",
        "until" => "p.effective_until",
        "state" => "p.active",
        _ => "s.name",
    };
    order_sql(expr, browse.descending, "p.id DESC")
}

async fn browse_prices(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    browse: &ListBrowse,
) -> Result<ListPage<PriceAgreement>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let (pattern, offset, limit) = prepare(browse)?;
    let from = r#"FROM supply_chain_purchasing_price_agreements p
        JOIN supply_chain_purchasing_suppliers s
          ON s.id=p.supplier_id AND s.company_id=p.company_id AND s.tenant_id=p.tenant_id
        LEFT JOIN companies c ON c.tenant_id=p.tenant_id AND c.id=p.company_id
        WHERE p.tenant_id=$1 AND p.company_id = ANY($2) AND p.company_id > 0
          AND ($3::text IS NULL OR s.name ILIKE $3 ESCAPE '\'
               OR s.code ILIKE $3 ESCAPE '\'
               OR p.external_item_ref ILIKE $3 ESCAPE '\')"#;
    let total: i64 = client
        .query_one(
            &format!("SELECT COUNT(*)::bigint {from}"),
            &[&tenant, &companies, &pattern],
        )
        .await?
        .get(0);
    let rows = client
        .query(
            &format!(
                "SELECT {PRICE_COLUMNS} {from} ORDER BY {} LIMIT $4 OFFSET $5",
                price_sort(browse)
            ),
            &[&tenant, &companies, &pattern, &limit, &offset],
        )
        .await?
        .iter()
        .map(prices::from_row)
        .collect::<Result<Vec<_>>>()?;
    Ok(ListPage { rows, total })
}

fn request_sort(browse: &ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "title" => "r.title",
        "lines" => {
            "(SELECT count(*) FROM supply_chain_purchasing_request_lines l WHERE l.request_id=r.id AND l.tenant_id=r.tenant_id)"
        }
        "needed_by" => "r.needed_on",
        "status" => "r.status",
        _ => "r.request_number",
    };
    order_sql(expr, browse.descending, "r.id DESC")
}

async fn browse_requests(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    status: Option<RequestStatus>,
    approver: Option<i64>,
    browse: &ListBrowse,
) -> Result<ListPage<Request>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let (pattern, offset, limit) = prepare(browse)?;
    let status = status.map(RequestStatus::as_str);
    let from = r#"FROM supply_chain_purchasing_requests r
        LEFT JOIN companies c ON c.tenant_id=r.tenant_id AND c.id=r.company_id
        WHERE r.tenant_id=$1 AND r.company_id = ANY($2) AND r.company_id > 0
          AND ($3::text IS NULL OR r.status=$3)
          AND ($4::text IS NULL OR r.request_number::text ILIKE $4 ESCAPE '\'
               OR r.title ILIKE $4 ESCAPE '\'
               OR COALESCE(r.category, '') ILIKE $4 ESCAPE '\'
               OR EXISTS (
                    SELECT 1 FROM supply_chain_purchasing_request_lines l
                    WHERE l.request_id=r.id AND l.tenant_id=r.tenant_id AND l.description ILIKE $4 ESCAPE '\'
               ))
          AND ($5::bigint IS NULL
               OR (r.status='submitted' AND r.approval_request_id IS NULL
                   AND r.submitted_by_user_id<>$5))"#;
    let total: i64 = client
        .query_one(
            &format!("SELECT COUNT(*)::bigint {from}"),
            &[&scope.tenant(), &companies, &status, &pattern, &approver],
        )
        .await?
        .get(0);
    let columns = qualify(requests::columns(), "r");
    let mut list = client
        .query(
            &format!(
                "SELECT {columns} {from} ORDER BY {} LIMIT $6 OFFSET $7",
                request_sort(browse)
            ),
            &[
                &scope.tenant(),
                &companies,
                &status,
                &pattern,
                &approver,
                &limit,
                &offset,
            ],
        )
        .await?
        .iter()
        .map(requests::from_row)
        .collect::<Result<Vec<_>>>()?;
    let ids: Vec<i64> = list.iter().map(|request| request.id).collect();
    if !ids.is_empty() {
        let rows = client
            .query(
                &format!(
                    "SELECT request_id,{} FROM supply_chain_purchasing_request_lines WHERE tenant_id=$1 AND request_id = ANY($2) ORDER BY request_id,line_number",
                    requests::LINE_COLUMNS
                ),
                &[&scope.tenant(), &ids],
            )
            .await?;
        requests::attach_lines(&mut list, &rows)?;
        money::price_requests(client, scope, &mut list).await?;
    }
    Ok(ListPage { rows: list, total })
}

impl Purchasing {
    /// Purchase orders matching `browse.search` (number, reference, opening
    /// reference, supplier name or code), ordered by a list column, one page at
    /// a time. `status` `None` is every status. When `overdue_before` is
    /// `Some(date)`, keeps only non-opening open-delivery orders (`sent` or
    /// `partially_received`) whose `expected_on` is strictly before `date`.
    /// Capability [`VIEW`].
    pub async fn browse_orders(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<OrderStatus>,
        overdue_before: Option<jiff::civil::Date>,
        browse: &ListBrowse,
    ) -> Result<ListPage<Order>> {
        prepare(browse)?;
        if companies.is_empty() {
            return Ok(ListPage {
                rows: vec![],
                total: 0,
            });
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        orders::browse(
            &**client,
            scope,
            companies,
            status,
            overdue_before,
            None,
            browse,
        )
        .await
    }

    /// Submitted orders `scope` may approve in `companies`: the ones its
    /// bell's To do counts. Capabilities [`VIEW`] and [`APPROVE_ORDERS`].
    pub async fn browse_orders_to_approve(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        overdue_before: Option<jiff::civil::Date>,
        browse: &ListBrowse,
    ) -> Result<ListPage<Order>> {
        prepare(browse)?;
        let client = db.get().await?;
        let companies = approvable(&**client, scope, companies, APPROVE_ORDERS).await?;
        let me = Some(scope.user());
        orders::browse(
            &**client,
            scope,
            &companies,
            None,
            overdue_before,
            me,
            browse,
        )
        .await
    }

    /// Non-opening sent and partially received orders for the receive form. A
    /// blank search returns the newest `limit` (1 to 50). A search matches
    /// order number, reference, supplier name or supplier code across every
    /// such order, still at most `limit` rows. Capability [`VIEW`].
    pub async fn receivable_orders(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        search: &str,
        limit: i64,
    ) -> Result<Vec<ReceivableOrder>> {
        if !(1..=50).contains(&limit) {
            return Err(Error::Invalid);
        }
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        orders::receivable(&**client, scope, companies, &like_pattern(search), limit).await
    }

    /// Price agreements matching supplier name, supplier code or item
    /// reference. Capability [`VIEW`].
    pub async fn browse_price_agreements(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        browse: &ListBrowse,
    ) -> Result<ListPage<PriceAgreement>> {
        prepare(browse)?;
        if companies.is_empty() {
            return Ok(ListPage {
                rows: vec![],
                total: 0,
            });
        }
        let client = db.get().await?;
        prove_companies(&**client, scope, companies, VIEW).await?;
        browse_prices(&**client, scope.tenant(), companies, browse).await
    }

    /// Purchase requests matching number, title, category or a line
    /// description. `status` `None` is every status. Capability [`VIEW`].
    pub async fn browse_requests(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<RequestStatus>,
        browse: &ListBrowse,
    ) -> Result<ListPage<Request>> {
        prepare(browse)?;
        if companies.is_empty() {
            return Ok(ListPage {
                rows: vec![],
                total: 0,
            });
        }
        let client = db.get().await?;
        prove_companies(&**client, scope, companies, VIEW).await?;
        browse_requests(&**client, scope, companies, status, None, browse).await
    }

    /// Submitted requests `scope` may approve in `companies`: the ones its
    /// bell's To do counts. A request under approval rules is not here; it
    /// waits in Workflow. Capabilities [`VIEW`] and [`APPROVE_REQUESTS`].
    pub async fn browse_requests_to_approve(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        browse: &ListBrowse,
    ) -> Result<ListPage<Request>> {
        prepare(browse)?;
        let client = db.get().await?;
        let companies = approvable(&**client, scope, companies, APPROVE_REQUESTS).await?;
        let me = Some(scope.user());
        browse_requests(&**client, scope, &companies, None, me, browse).await
    }

    /// Whether a submitted request in `companies` waits in Workflow instead,
    /// so an empty [`Self::browse_requests_to_approve`] can say so.
    pub(crate) async fn requests_in_workflow(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
    ) -> Result<bool> {
        let client = db.get().await?;
        let companies = approvable(&**client, scope, companies, APPROVE_REQUESTS).await?;
        Ok(client
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM supply_chain_purchasing_requests \
                 WHERE tenant_id=$1 AND company_id=ANY($2) AND status='submitted' \
                   AND approval_request_id IS NOT NULL)",
                &[&scope.tenant(), &companies],
            )
            .await?
            .get(0))
    }

    /// Purchase returns matching return number, order number or reason.
    /// Capability [`VIEW`].
    pub async fn browse_returns(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        browse: &ListBrowse,
    ) -> Result<ListPage<GoodsReturn>> {
        prepare(browse)?;
        if companies.is_empty() {
            return Ok(ListPage {
                rows: vec![],
                total: 0,
            });
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        returns::browse(&**client, scope.tenant(), companies, browse).await
    }

    /// Delivery notices for one company, matching notice number, order
    /// number, supplier code or name, reference or forwarder code or name.
    /// Capability [`VIEW`].
    pub async fn browse_delivery_notices(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        browse: &ListBrowse,
    ) -> Result<ListPage<DeliveryNotice>> {
        prepare(browse)?;
        let client = db.get().await?;
        crate::authorize(&**client, scope, company_id, VIEW).await?;
        delivery::browse_notices(&**client, scope, company_id, browse).await
    }

    /// One delivery notice with its lines, history and freight bills, or
    /// `None`. Capability [`VIEW`].
    pub async fn get_delivery_notice(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        notice_id: i64,
    ) -> Result<Option<DeliveryNotice>> {
        if notice_id < 1 {
            return Ok(None);
        }
        let client = db.get().await?;
        crate::authorize(&**client, scope, company_id, VIEW).await?;
        delivery::get_notice(&**client, scope, company_id, notice_id).await
    }

    /// Supplier ids in `companies` whose name or code matches `search`.
    /// A blank search matches nothing. Capability [`VIEW`].
    pub async fn supplier_ids_matching(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        search: &str,
    ) -> Result<Vec<i64>> {
        let Some(pattern) = like_pattern(search) else {
            return Ok(Vec::new());
        };
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        suppliers::ids_matching(&**client, scope.tenant(), companies, &pattern).await
    }

    /// Names for supplier ids the caller already holds. Missing ids are
    /// absent. Capability [`VIEW`].
    pub async fn supplier_names(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        ids: &[i64],
    ) -> Result<HashMap<i64, String>> {
        if companies.is_empty() || ids.is_empty() {
            return Ok(HashMap::new());
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        suppliers::names_for(&**client, scope.tenant(), companies, ids).await
    }
}
