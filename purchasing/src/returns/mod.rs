//! Purchase returns: goods sent back against received order lines. Posting
//! reduces received quantity and, when the order is closed, reopens it to
//! partially received first. With no published purchase-return approval rule,
//! an authorized buyer posts in one step; with a rule, submission opens a
//! `base/workflow` round (`supply_chain.purchase_return`).
use crate::orders::locked;
use crate::validate::{quantity, Checks};
use crate::{FieldError, OrderStatus, Refusal, DEFAULT_LIMIT, MAX_LIMIT};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::time::SystemTime;
use tokio_postgres::{GenericClient, Row};

pub(crate) const COLUMNS: &str = "id,return_number,order_id,status,reason,created_by_user_id,created_by_impersonator_id,submitted_by_user_id,submitted_at,posted_by_user_id,posted_at,cancelled_at,inserted_at,updated_at,(SELECT o.order_number FROM supply_chain_purchasing_orders o WHERE o.id=supply_chain_purchasing_returns.order_id AND o.company_id=supply_chain_purchasing_returns.company_id AND o.tenant_id=supply_chain_purchasing_returns.tenant_id),company_id,version,approval_request_id,approval_pending";
const LINE_COLUMNS: &str = "id,order_line_id,description,quantity,unit_price";

/// Where a purchase return is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnStatus {
    Draft,
    Submitted,
    Posted,
    Cancelled,
}
impl ReturnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::Posted => "posted",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Draft, Self::Submitted, Self::Posted, Self::Cancelled]
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// A purchase return and the lines it sends back.
#[derive(Clone, Debug)]
pub struct GoodsReturn {
    pub id: i64,
    pub return_number: i64,
    pub order_id: i64,
    pub order_number: i64,
    pub status: ReturnStatus,
    pub reason: Option<String>,
    pub version: i64,
    pub approval_request_id: Option<i64>,
    pub approval_pending: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub submitted_by_user_id: Option<i64>,
    pub submitted_at: Option<SystemTime>,
    pub posted_by_user_id: Option<i64>,
    pub posted_at: Option<SystemTime>,
    pub cancelled_at: Option<SystemTime>,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    /// Operating company that owns this return. Never 0.
    pub company_id: i64,
    pub lines: Vec<GoodsReturnLine>,
}

#[derive(Clone, Debug)]
pub struct GoodsReturnLine {
    pub id: i64,
    pub order_line_id: i64,
    pub description: String,
    pub quantity: Decimal,
    pub unit_price: Decimal,
}

/// A return as a form submits it. Quantity is the text typed.
#[derive(Clone, Debug, Default)]
pub struct NewGoodsReturn {
    pub order_id: Option<i64>,
    pub reason: String,
    pub lines: Vec<ReturnLineInput>,
}

#[derive(Clone, Debug, Default)]
pub struct ReturnLineInput {
    pub order_line_id: i64,
    pub quantity: String,
}

/// Which returns a list returns.
#[derive(Clone, Copy, Debug)]
pub struct ReturnQuery {
    pub status: Option<ReturnStatus>,
    pub order_id: Option<i64>,
    pub limit: i64,
}
impl Default for ReturnQuery {
    fn default() -> Self {
        Self {
            status: None,
            order_id: None,
            limit: DEFAULT_LIMIT,
        }
    }
}

fn status(value: &str) -> Result<ReturnStatus> {
    ReturnStatus::parse(value).ok_or(Error::Internal)
}

pub(crate) fn from_row(row: &Row) -> Result<GoodsReturn> {
    Ok(GoodsReturn {
        id: row.try_get(0)?,
        return_number: row.try_get(1)?,
        order_id: row.try_get(2)?,
        order_number: row.try_get(14)?,
        status: status(row.try_get(3)?)?,
        reason: row.try_get(4)?,
        version: row.try_get(16)?,
        approval_request_id: row.try_get(17)?,
        approval_pending: row.try_get(18)?,
        created_by_user_id: row.try_get(5)?,
        created_by_impersonator_id: row.try_get(6)?,
        submitted_by_user_id: row.try_get(7)?,
        submitted_at: row.try_get(8)?,
        posted_by_user_id: row.try_get(9)?,
        posted_at: row.try_get(10)?,
        cancelled_at: row.try_get(11)?,
        inserted_at: row.try_get(12)?,
        updated_at: row.try_get(13)?,
        company_id: row.try_get(15)?,
        lines: Vec::new(),
    })
}

fn line_from_row(row: &Row) -> Result<GoodsReturnLine> {
    Ok(GoodsReturnLine {
        id: row.try_get(0)?,
        order_line_id: row.try_get(1)?,
        description: row.try_get(2)?,
        quantity: row.try_get(3)?,
        unit_price: row.try_get(4)?,
    })
}

pub(crate) fn to_json(goods: &GoodsReturn) -> Value {
    json!({
        "id": goods.id, "return_number": goods.return_number, "order_id": goods.order_id,
        "status": goods.status.as_str(), "reason": goods.reason,
        "version": goods.version,
        "approval_request_id": goods.approval_request_id,
        "approval_pending": goods.approval_pending,
        "created_by_user_id": goods.created_by_user_id,
        "created_by_impersonator_id": goods.created_by_impersonator_id,
        "submitted_by_user_id": goods.submitted_by_user_id,
        "posted_by_user_id": goods.posted_by_user_id,
    })
}

fn line_json(return_id: i64, line: &GoodsReturnLine) -> Value {
    json!({
        "id": line.id, "return_id": return_id, "order_line_id": line.order_line_id,
        "description": line.description, "quantity": line.quantity.to_string(),
        "unit_price": line.unit_price.to_string(),
    })
}

async fn lines_of(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    return_id: i64,
) -> Result<Vec<GoodsReturnLine>> {
    client
        .query(
            &format!(
                "SELECT {LINE_COLUMNS} FROM supply_chain_purchasing_return_lines WHERE tenant_id=$1 AND return_id=$2 ORDER BY id"
            ),
            &[&tenant, &return_id],
        )
        .await?
        .iter()
        .map(line_from_row)
        .collect()
}

pub(crate) async fn load(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    id: i64,
    lock: bool,
) -> Result<Option<GoodsReturn>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM supply_chain_purchasing_returns WHERE tenant_id=$1 AND company_id=$2 AND id=$3{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let Some(row) = client.query_opt(&sql, &[&tenant, &company_id, &id]).await? else {
        return Ok(None);
    };
    let mut goods = from_row(&row)?;
    goods.lines = lines_of(client, tenant, goods.id).await?;
    Ok(Some(goods))
}

pub(crate) async fn list(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    query: ReturnQuery,
) -> Result<Vec<GoodsReturn>> {
    let limit = query.limit.clamp(1, MAX_LIMIT);
    let status = query.status.map(ReturnStatus::as_str);
    let rows = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_returns \
                 WHERE tenant_id=$1 AND company_id=$2 \
                   AND ($3::text IS NULL OR status=$3) AND ($4::bigint IS NULL OR order_id=$4) \
                 ORDER BY return_number DESC LIMIT $5"
            ),
            &[&tenant, &company_id, &status, &query.order_id, &limit],
        )
        .await?;
    let mut goods = Vec::with_capacity(rows.len());
    for row in &rows {
        let mut one = from_row(row)?;
        one.lines = lines_of(client, tenant, one.id).await?;
        goods.push(one);
    }
    Ok(goods)
}

/// Returns in every positive `companies` id. An empty slice reads nothing.
/// Company 0 is never queried.
pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    query: ReturnQuery,
) -> Result<Vec<GoodsReturn>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let limit = query.limit.clamp(1, MAX_LIMIT);
    let status = query.status.map(ReturnStatus::as_str);
    let rows = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_returns \
                 WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0 \
                   AND ($3::text IS NULL OR status=$3) AND ($4::bigint IS NULL OR order_id=$4) \
                 ORDER BY inserted_at DESC, id DESC LIMIT $5"
            ),
            &[&tenant, &companies, &status, &query.order_id, &limit],
        )
        .await?;
    let mut goods = Vec::with_capacity(rows.len());
    for row in &rows {
        let mut one = from_row(row)?;
        one.lines = lines_of(client, tenant, one.id).await?;
        goods.push(one);
    }
    Ok(goods)
}

const RETURN_COLUMNS: &str = "r.id,r.return_number,r.order_id,r.status,r.reason,r.created_by_user_id,r.created_by_impersonator_id,r.submitted_by_user_id,r.submitted_at,r.posted_by_user_id,r.posted_at,r.cancelled_at,r.inserted_at,r.updated_at,(SELECT o.order_number FROM supply_chain_purchasing_orders o WHERE o.id=r.order_id AND o.company_id=r.company_id AND o.tenant_id=r.tenant_id),r.company_id,r.version,r.approval_request_id,r.approval_pending";

fn return_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "order" => "(SELECT o.order_number FROM supply_chain_purchasing_orders o WHERE o.id=r.order_id AND o.company_id=r.company_id AND o.tenant_id=r.tenant_id)",
        "status" => "r.status",
        "reason" => "r.reason",
        "lines" => "(SELECT count(*) FROM supply_chain_purchasing_return_lines l WHERE l.return_id=r.id AND l.tenant_id=r.tenant_id)",
        _ => "r.return_number",
    };
    crate::browse::order_sql(expr, browse.descending, "r.id DESC")
}

pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<GoodsReturn>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let from = r#"FROM supply_chain_purchasing_returns r
        LEFT JOIN companies c ON c.tenant_id=r.tenant_id AND c.id=r.company_id
        WHERE r.tenant_id=$1 AND r.company_id = ANY($2) AND r.company_id > 0
          AND ($3::text IS NULL OR r.return_number::text ILIKE $3 ESCAPE '\'
               OR COALESCE(r.reason, '') ILIKE $3 ESCAPE '\'
               OR EXISTS (
                    SELECT 1 FROM supply_chain_purchasing_orders o
                    WHERE o.id=r.order_id AND o.company_id=r.company_id AND o.tenant_id=r.tenant_id
                      AND o.order_number::text ILIKE $3 ESCAPE '\'
               ))"#;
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
                "SELECT {RETURN_COLUMNS} {from} ORDER BY {} LIMIT $4 OFFSET $5",
                return_sort(browse)
            ),
            &[&tenant, &companies, &pattern, &limit, &offset],
        )
        .await?;
    let mut goods = Vec::with_capacity(rows.len());
    for row in &rows {
        goods.push(from_row(row)?);
    }
    let ids: Vec<i64> = goods.iter().map(|row| row.id).collect();
    if !ids.is_empty() {
        let lines = client
            .query(
                &format!(
                    "SELECT return_id,{LINE_COLUMNS} FROM supply_chain_purchasing_return_lines WHERE tenant_id=$1 AND return_id = ANY($2) ORDER BY return_id, id"
                ),
                &[&tenant, &ids],
            )
            .await?;
        for row in &lines {
            let return_id: i64 = row.try_get(0)?;
            let line = GoodsReturnLine {
                id: row.try_get(1)?,
                order_line_id: row.try_get(2)?,
                description: row.try_get(3)?,
                quantity: row.try_get(4)?,
                unit_price: row.try_get(5)?,
            };
            if let Some(one) = goods.iter_mut().find(|one| one.id == return_id) {
                one.lines.push(line);
            }
        }
    }
    Ok(crate::ListPage { rows: goods, total })
}

/// The company that owns `id` in this tenant, or `None` when it is not here.
/// Company 0 is never returned.
pub(crate) async fn company_of(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<i64>> {
    Ok(client
        .query_opt(
            "SELECT company_id FROM supply_chain_purchasing_returns \
             WHERE tenant_id=$1 AND id=$2 AND company_id > 0",
            &[&tenant, &id],
        )
        .await?
        .map(|row| row.get(0)))
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    id: i64,
) -> Result<Option<GoodsReturn>> {
    load(client, tenant, company_id, id, false).await
}

// Drafts reserve against one another, but they cannot displace a return
// already awaiting approval if Receiving corrects an earlier receipt.
async fn reserved(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    except_return: i64,
    include_drafts: bool,
) -> Result<std::collections::HashMap<i64, Decimal>> {
    let rows = client
        .query(
            "SELECT l.order_line_id, SUM(l.quantity) FROM supply_chain_purchasing_return_lines l \
             JOIN supply_chain_purchasing_returns r ON r.id=l.return_id AND r.tenant_id=l.tenant_id AND r.company_id=l.company_id \
             WHERE l.tenant_id=$1 AND l.company_id=$2 AND r.order_id=$3 AND r.id <> $4 \
             AND (r.status='submitted' OR ($5 AND r.status='draft')) GROUP BY l.order_line_id",
            &[&scope.tenant(), &company_id, &order_id, &except_return, &include_drafts],
        )
        .await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect()
}

struct ValidLine {
    order_line_id: i64,
    description: String,
    quantity: Decimal,
    unit_price: Decimal,
}

async fn validate_lines(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    except_return: i64,
    lines: &[ReturnLineInput],
) -> Result<std::result::Result<Vec<ValidLine>, Refusal>> {
    if lines.is_empty() {
        return Ok(Err(Refusal::NoLines));
    }
    let order = match locked(tx, scope, company_id, order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if order.opening {
        return Ok(Err(Refusal::OpeningOrder));
    }
    if !matches!(
        order.status,
        OrderStatus::PartiallyReceived | OrderStatus::Closed
    ) {
        return Ok(Err(Refusal::InvalidTransition {
            status: order.status.as_str(),
            target: "returned",
        }));
    }
    let reservations = reserved(tx.sql(), scope, company_id, order_id, except_return, true).await?;
    let mut checks = Checks::default();
    let mut valid = Vec::with_capacity(lines.len());
    let mut seen = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        if seen.contains(&line.order_line_id) {
            checks.take_line(
                number,
                Err::<i64, _>(FieldError::new(
                    "order_line_id",
                    "is already on this return",
                )),
            );
            continue;
        }
        seen.push(line.order_line_id);
        let Some(order_line) = order
            .lines
            .iter()
            .find(|item| item.id == line.order_line_id)
        else {
            checks.take_line(
                number,
                Err::<i64, _>(FieldError::new(
                    "order_line_id",
                    "is not a current line of this order",
                )),
            );
            continue;
        };
        let quantity = checks.take_line(number, quantity("quantity", &line.quantity));
        let held = reservations
            .get(&order_line.id)
            .copied()
            .unwrap_or_default();
        if quantity + held > order_line.received_quantity {
            checks.take_line(
                number,
                Err::<Decimal, _>(FieldError::new(
                    "quantity",
                    "is more than the received quantity still available to return",
                )),
            );
        }
        valid.push(ValidLine {
            order_line_id: order_line.id,
            description: order_line.description.clone(),
            quantity,
            unit_price: order_line.unit_price,
        });
    }
    Ok(checks.finish().map(|()| valid).map_err(Refusal::Invalid))
}

async fn insert_lines(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    return_id: i64,
    lines: &[ValidLine],
    changes: &mut Vec<Change>,
) -> Result<()> {
    for line in lines {
        let row = sql
            .query_one(
                &format!(
                    "INSERT INTO supply_chain_purchasing_return_lines(tenant_id,company_id,return_id,order_line_id,description,quantity,unit_price) \
                     VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING {LINE_COLUMNS}"
                ),
                &[
                    &tenant, &company_id, &return_id, &line.order_line_id, &line.description,
                    &line.quantity, &line.unit_price,
                ],
            )
            .await?;
        let saved = line_from_row(&row)?;
        changes.push(Change {
            kind: "supply_chain.purchasing.return_line".into(),
            id: saved.id,
            old: json!({}),
            new: line_json(return_id, &saved),
        });
    }
    Ok(())
}

async fn insert_event(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    return_id: i64,
    from: Option<&str>,
    to: &str,
    actor: (i64, Option<i64>),
    reason: Option<&str>,
) -> Result<Change> {
    let row = sql
        .query_one(
            "INSERT INTO supply_chain_purchasing_return_events(tenant_id,company_id,return_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
            &[&tenant, &company_id, &return_id, &from, &to, &actor.0, &actor.1, &reason],
        )
        .await?;
    let id: i64 = row.try_get(0)?;
    Ok(Change {
        kind: "supply_chain.purchasing.return_event".into(),
        id,
        old: json!({}),
        new: json!({
            "id": id, "return_id": return_id, "from_status": from, "to_status": to,
            "actor_user_id": actor.0, "reason": reason,
        }),
    })
}

mod writes;

pub(crate) use writes::{
    apply_workflow_outcome, cancel, check_returnable_order, check_submit, create, submit, update,
};
