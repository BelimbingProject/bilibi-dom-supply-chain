//! Search, sort and page reads for the purchasing lists. The older `list_*`
//! calls stay capped for agents. These reads authorize the same view
//! capability and return one page plus the count of every match.
use crate::{
    delivery, orders, prices, requests, returns, suppliers, DeliveryNotice, GoodsReturn, Order,
    OrderStatus, PriceAgreement, Purchasing, Request, RequestStatus, VIEW,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use std::collections::HashMap;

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

impl Purchasing {
    /// Purchase orders matching `browse.search` (number, reference, supplier
    /// name or code), ordered by a list column, one page at a time.
    /// `status` `None` is every status. Capability [`VIEW`].
    pub async fn browse_orders(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<OrderStatus>,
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
        orders::browse(&**client, scope, companies, status, browse).await
    }

    /// Sent and partially received orders for the receive form. A blank
    /// search returns the newest `limit` (1 to 50). A search matches order
    /// number, reference, supplier name or supplier code across every such
    /// order, still at most `limit` rows. Capability [`VIEW`].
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
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        prices::browse(&**client, scope.tenant(), companies, browse).await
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
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        requests::browse(&**client, scope, companies, status, browse).await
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
