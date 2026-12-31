//! Forwarders, delivery notices and freight bills: the tables' SQL, the
//! reads, and the writes both the staff page and the supplier/forwarder
//! portal call. Private to the facade; the types are in `delivery_types`.
//!
//! Every read carries the tenant predicate. A portal caller's rows are
//! further limited to the party ids its `PortalScope` binds (see
//! `delivery_portal`), and a staff caller to the one company it authorized.
use crate::delivery_types::{
    DeliveryEvent, DeliveryLine, DeliveryNotice, DeliveryStatus, NewDeliveryLine, NewDeliveryNotice,
};
use crate::validate::{date, optional_text, Checks, INVALID};
use crate::{FieldError, OrderStatus, Outcome, Refusal};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;
use tokio_postgres::{GenericClient, Row};

// ---------------------------------------------------------------------------
// Delivery notices

pub(crate) const NOTICE_SELECT: &str = "SELECT n.id,n.company_id,n.notice_number,n.order_id,o.order_number,\
 n.supplier_id,s.code,n.forwarder_id,f.code,f.name,n.status,n.reference,\
 to_char(n.expected_on,'YYYY-MM-DD'),n.notes,n.documents,n.version,n.submitted_at,\
 n.decided_at,n.decision_reason,n.decided_by_user_id,n.created_by_user_id,\
 n.created_by_impersonator_id,n.inserted_at,n.updated_at,o.status,o.opening,s.name \
 FROM supply_chain_purchasing_delivery_notices n \
 JOIN supply_chain_purchasing_orders o ON o.id=n.order_id AND o.company_id=n.company_id AND o.tenant_id=n.tenant_id \
 JOIN supply_chain_purchasing_suppliers s ON s.id=n.supplier_id AND s.company_id=n.company_id AND s.tenant_id=n.tenant_id \
 LEFT JOIN supply_chain_purchasing_forwarders f ON f.id=n.forwarder_id AND f.company_id=n.company_id AND f.tenant_id=n.tenant_id";

fn delivery_status(value: &str) -> Result<DeliveryStatus> {
    DeliveryStatus::parse(value).ok_or(Error::Internal)
}

pub(crate) fn notice_from_row(row: &Row) -> Result<DeliveryNotice> {
    Ok(DeliveryNotice {
        id: row.try_get(0)?,
        company_id: row.try_get(1)?,
        notice_number: row.try_get(2)?,
        order_id: row.try_get(3)?,
        order_number: row.try_get(4)?,
        supplier_id: row.try_get(5)?,
        supplier_code: row.try_get(6)?,
        supplier_name: row.try_get(26)?,
        forwarder_id: row.try_get(7)?,
        forwarder_code: row.try_get(8)?,
        forwarder_name: row.try_get(9)?,
        status: delivery_status(row.try_get::<_, String>(10)?.as_str())?,
        reference: row.try_get(11)?,
        expected_on: row.try_get(12)?,
        notes: row.try_get(13)?,
        documents: serde_json::from_value(row.try_get(14)?).map_err(|_| Error::Internal)?,
        version: row.try_get(15)?,
        submitted_at: row.try_get(16)?,
        decided_at: row.try_get(17)?,
        decision_reason: row.try_get(18)?,
        decided_by_user_id: row.try_get(19)?,
        created_by_user_id: row.try_get(20)?,
        created_by_impersonator_id: row.try_get(21)?,
        inserted_at: row.try_get(22)?,
        updated_at: row.try_get(23)?,
        order_open: !row.try_get::<_, bool>(25)?
            && order_status(row.try_get(24)?)?.is_open_delivery(),
        lines: Vec::new(),
        events: Vec::new(),
        bills: Vec::new(),
    })
}

pub(crate) fn notice_json(notice: &DeliveryNotice) -> Value {
    json!({
        "id": notice.id, "company_id": notice.company_id,
        "notice_number": notice.notice_number, "order_id": notice.order_id,
        "supplier_id": notice.supplier_id, "forwarder_id": notice.forwarder_id,
        "status": notice.status.as_str(), "reference": notice.reference,
        "expected_on": notice.expected_on, "notes": notice.notes,
        "documents": notice.documents, "version": notice.version,
        "submitted_at": notice.submitted_at, "decided_at": notice.decided_at,
        "decision_reason": notice.decision_reason,
    })
}

pub(crate) const NOTICE_CLAIMS: &str =
    "SELECT versions.current_line_id, n.id AS notice_id,
            sum(LEAST(GREATEST(l.quantity-l.received_quantity,0),
                      GREATEST(followed.quantity-followed.received_quantity,0))) AS quantity
     FROM versions
     JOIN supply_chain_purchasing_order_lines followed ON followed.id=versions.current_line_id
     JOIN supply_chain_purchasing_delivery_notices n ON n.tenant_id=$1 AND n.order_id=versions.order_id
     JOIN supply_chain_purchasing_delivery_notice_lines l
       ON (l.tenant_id,l.company_id,l.notice_id)=(n.tenant_id,n.company_id,n.id)
       AND l.order_line_id=versions.line_id
     WHERE n.status IN ('submitted','accepted')
     GROUP BY versions.current_line_id,n.id";

fn available(ordered: Decimal, received: Decimal, elsewhere: Decimal) -> Decimal {
    (ordered - received - elsewhere).max(Decimal::ZERO)
}

pub(crate) fn balance(
    ordered: Decimal,
    received: Decimal,
    announced: Decimal,
) -> crate::NoticeBalance {
    crate::NoticeBalance {
        announced,
        available: available(ordered, received, announced),
    }
}

async fn open_quantities(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    order_id: i64,
    notice_id: Option<i64>,
    line_ids: &[i64],
) -> Result<std::collections::HashMap<i64, (i64, Decimal)>> {
    client
        .query(
            &format!(
                "WITH versions AS MATERIALIZED (
                    SELECT $3::bigint AS order_id,v.* FROM supply_chain_purchasing_notice_line_versions($1,$2,$3) v
                  ), totals AS (
                    SELECT current_line_id,sum(quantity) AS quantity FROM ({NOTICE_CLAIMS}) claims
                    WHERE notice_id IS DISTINCT FROM $4::bigint GROUP BY current_line_id
                  )
                  SELECT versions.line_id,ol.id,ol.quantity,ol.received_quantity,COALESCE(totals.quantity,0)
                  FROM versions
                  JOIN supply_chain_purchasing_order_lines ol ON ol.id=versions.current_line_id
                  LEFT JOIN totals ON totals.current_line_id=ol.id \
                  WHERE ol.tenant_id=$1 AND ol.company_id=$2 AND ol.order_id=$3 \
                    AND versions.line_id=ANY($5)"
            ),
            &[&tenant, &company_id, &order_id, &notice_id, &line_ids],
        )
        .await?
        .iter()
        .map(|row| {
            Ok((
                row.try_get(0)?,
                (
                    row.try_get(1)?,
                    available(row.try_get(2)?, row.try_get(3)?, row.try_get(4)?),
                ),
            ))
        })
        .collect()
}

/// Attaches lines, history and bills to notice headers, in a few reads for
/// the whole page rather than a round trip per row.
pub(crate) async fn load_notice_details(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    notices: &mut [DeliveryNotice],
    portal: bool,
    forwarders: Option<&[i64]>,
) -> Result<()> {
    let tenant = scope.tenant();
    if notices.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = notices.iter().map(|notice| notice.id).collect();
    let forwarders = forwarders.map(<[i64]>::to_vec);
    let lines = client
        .query(
            &format!("WITH orders AS (
               SELECT DISTINCT n.tenant_id,n.company_id,n.order_id
               FROM supply_chain_purchasing_delivery_notices n
               WHERE n.tenant_id=$1 AND n.id=ANY($2)
             ), versions AS MATERIALIZED (
               SELECT o.order_id,v.* FROM orders o CROSS JOIN LATERAL
                 supply_chain_purchasing_notice_line_versions(o.tenant_id,o.company_id,o.order_id) v
             ), claims AS MATERIALIZED ({NOTICE_CLAIMS}),
             totals AS (SELECT current_line_id,sum(quantity) AS quantity FROM claims GROUP BY current_line_id)
             SELECT l.notice_id,l.id, \
             CASE WHEN n.status='draft' THEN COALESCE(ol.id,saved.id) ELSE saved.id END, \
             saved.line_number,saved.description,saved.unit, \
             CASE WHEN $4::bigint[] IS NULL THEN COALESCE(ol.quantity,saved.quantity) ELSE 0 END,
             CASE WHEN $4::bigint[] IS NULL THEN COALESCE(ol.received_quantity,saved.received_quantity) ELSE 0 END,
             CASE WHEN $4::bigint[] IS NULL THEN COALESCE(totals.quantity,0)-COALESCE(claims.quantity,0) ELSE 0 END, \
             l.quantity,ol.id IS NOT NULL,l.order_line_id,l.received_quantity,saved.external_item_ref,ol.id, \
             CASE WHEN n.status='received' OR o.status IN ('closed','cancelled') OR latest.id IS NULL THEN 0 \
                  ELSE GREATEST(latest.quantity-latest.received_quantity,0) END \
             FROM supply_chain_purchasing_delivery_notice_lines l \
             JOIN supply_chain_purchasing_delivery_notices n ON (n.tenant_id,n.company_id,n.id)=(l.tenant_id,l.company_id,l.notice_id) \
             JOIN supply_chain_purchasing_orders o ON (o.tenant_id,o.company_id,o.id)=(n.tenant_id,n.company_id,n.order_id) \
             JOIN supply_chain_purchasing_order_lines saved ON (saved.tenant_id,saved.company_id,saved.id)=(l.tenant_id,l.company_id,l.order_line_id) \
             LEFT JOIN versions ON versions.line_id=saved.id \
             LEFT JOIN supply_chain_purchasing_order_lines latest ON latest.id=versions.current_line_id \
             LEFT JOIN supply_chain_purchasing_order_lines ol ON ol.id=versions.current_line_id AND (NOT $3::boolean OR o.sent_at IS NOT NULL) \
             LEFT JOIN totals ON totals.current_line_id=ol.id
             LEFT JOIN claims ON claims.current_line_id=ol.id AND claims.notice_id=n.id
             WHERE l.tenant_id=$1 AND l.notice_id = ANY($2) ORDER BY l.notice_id,saved.line_number"),
            &[&tenant, &ids, &portal, &forwarders],
        )
        .await?;
    let events = client
        .query(
            "SELECT notice_id,id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at \
             FROM supply_chain_purchasing_delivery_notice_events WHERE tenant_id=$1 AND notice_id = ANY($2) ORDER BY id",
            &[&tenant, &ids],
        )
        .await?;
    let mut bills = client
        .query(
            &format!(
                "{} WHERE b.tenant_id=$1 AND b.notice_id = ANY($2) \
                   AND ($3::bigint[] IS NULL OR b.forwarder_id=ANY($3)) ORDER BY b.id",
                crate::freight::BILL_SELECT
            ),
            &[&tenant, &ids, &forwarders],
        )
        .await?
        .iter()
        .map(crate::freight::from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::freight::complete(client, scope, &mut bills).await?;
    for notice in notices.iter_mut() {
        notice.order_open &= forwarders.is_none();
        notice.lines = lines
            .iter()
            .filter(|row| row.get::<_, i64>(0) == notice.id)
            .map(|row| {
                let ordered: Decimal = row.try_get(6)?;
                let received: Decimal = row.try_get(7)?;
                let elsewhere: Decimal = row.try_get(8)?;
                Ok(DeliveryLine {
                    id: row.try_get(1)?,
                    form_line_id: row.try_get(11)?,
                    order_line_id: row.try_get(2)?,
                    line_number: row.try_get(3)?,
                    description: row.try_get(4)?,
                    unit: row.try_get(5)?,
                    ordered,
                    received,
                    noticed_elsewhere: elsewhere,
                    open: if row.try_get(10)? {
                        available(ordered, received, elsewhere)
                    } else {
                        Decimal::ZERO
                    },
                    quantity: row.try_get(9)?,
                    arrived: row.try_get(12)?,
                    item_ref: row.try_get(13)?,
                    current_line_id: row.try_get(14)?,
                    room: row.try_get(15)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        notice.events = events
            .iter()
            .filter(|row| row.get::<_, i64>(0) == notice.id)
            .map(|row| {
                let from: Option<String> = row.try_get(2)?;
                Ok(DeliveryEvent {
                    id: row.try_get(1)?,
                    from_status: from.as_deref().map(delivery_status).transpose()?,
                    to_status: delivery_status(row.try_get::<_, String>(3)?.as_str())?,
                    actor_user_id: row.try_get(4)?,
                    actor_impersonator_id: row.try_get(5)?,
                    reason: row.try_get(6)?,
                    occurred_at: row.try_get(7)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        notice.bills = bills
            .iter()
            .filter(|bill| bill.notice_id == notice.id)
            .cloned()
            .collect();
    }
    Ok(())
}

fn notice_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "order" => "o.order_number",
        "supplier" => "s.name",
        "reference" => "n.reference",
        "status" => "n.status",
        "forwarder" => "f.code",
        "expected" => "n.expected_on",
        _ => "n.notice_number",
    };
    crate::browse::order_sql(expr, browse.descending, "n.id DESC")
}

pub(crate) async fn browse_notices(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<DeliveryNotice>> {
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let tenant = scope.tenant();
    let where_sql = r#"WHERE n.tenant_id=$1 AND n.company_id=$2
          AND ($3::text IS NULL OR n.notice_number::text ILIKE $3 ESCAPE '\'
               OR o.order_number::text ILIKE $3 ESCAPE '\'
               OR s.code ILIKE $3 ESCAPE '\'
               OR s.name ILIKE $3 ESCAPE '\'
               OR COALESCE(n.reference, '') ILIKE $3 ESCAPE '\'
               OR COALESCE(f.code, '') ILIKE $3 ESCAPE '\'
               OR COALESCE(f.name, '') ILIKE $3 ESCAPE '\')"#;
    let total: i64 = client
        .query_one(
            &format!(
                "SELECT COUNT(*)::bigint \
                 FROM supply_chain_purchasing_delivery_notices n \
                 JOIN supply_chain_purchasing_orders o ON o.id=n.order_id AND o.company_id=n.company_id AND o.tenant_id=n.tenant_id \
                 JOIN supply_chain_purchasing_suppliers s ON s.id=n.supplier_id AND s.company_id=n.company_id AND s.tenant_id=n.tenant_id \
                 LEFT JOIN supply_chain_purchasing_forwarders f ON f.id=n.forwarder_id AND f.company_id=n.company_id AND f.tenant_id=n.tenant_id \
                 {where_sql}"
            ),
            &[&tenant, &company_id, &pattern],
        )
        .await?
        .get(0);
    let mut notices = client
        .query(
            &format!(
                "{NOTICE_SELECT} {where_sql} ORDER BY {} LIMIT $4 OFFSET $5",
                notice_sort(browse)
            ),
            &[&tenant, &company_id, &pattern, &limit, &offset],
        )
        .await?
        .iter()
        .map(notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    load_notice_details(client, scope, &mut notices, false, None).await?;
    Ok(crate::ListPage {
        rows: notices,
        total,
    })
}

pub(crate) async fn get_notice(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    let tenant = scope.tenant();
    let mut notices = client
        .query(
            &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
            &[&tenant, &company_id, &notice_id],
        )
        .await?
        .iter()
        .map(notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    load_notice_details(client, scope, &mut notices, false, None).await?;
    Ok(notices.pop())
}

/// The 1-based line number of each input line that breaks a rule, so a
/// refusal can name it.
pub(crate) fn parse_quantity(line: usize, text: &str) -> std::result::Result<Decimal, FieldError> {
    let trimmed = text.trim();
    let quantity = Decimal::from_str(trimmed).map_err(|_| FieldError {
        field: "quantity",
        line: Some(line),
        message: INVALID.into(),
    })?;
    if quantity <= Decimal::ZERO
        || quantity.scale() > 4
        || quantity >= Decimal::from(10_000_000_000_000_000i64)
    {
        return Err(FieldError {
            field: "quantity",
            line: Some(line),
            message: INVALID.into(),
        });
    }
    Ok(quantity)
}

pub(crate) struct ValidNoticeLine {
    pub(crate) order_line_id: i64,
    pub(crate) quantity: Decimal,
}

/// Checks the notice's lines against the order's current lines and the open
/// quantity each still has: ordered, minus received, minus what other open
/// notices claim. `notice_id` is the notice being edited (a draft, so it
/// claims nothing) or `None` for a new one.
pub(crate) async fn validate_notice_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    order_id: i64,
    notice_id: Option<i64>,
    lines: &[NewDeliveryLine],
) -> Result<std::result::Result<Vec<ValidNoticeLine>, Refusal>> {
    if lines.is_empty() {
        return Ok(Err(Refusal::NoLines));
    }
    let mut valid = Vec::with_capacity(lines.len());
    let mut errors = Vec::new();
    let ids: Vec<_> = lines.iter().map(|line| line.order_line_id).collect();
    let mut open = open_quantities(client, tenant, company_id, order_id, notice_id, &ids).await?;
    let mut seen = std::collections::HashSet::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        let Some((current_id, remaining)) = open
            .remove(&line.order_line_id)
            .filter(|(id, _)| seen.insert(*id))
        else {
            errors.push(FieldError {
                field: "line",
                line: Some(number),
                message: INVALID.into(),
            });
            continue;
        };
        let quantity = match parse_quantity(number, &line.quantity) {
            Ok(quantity) => quantity,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        if quantity > remaining {
            errors.push(FieldError {
                field: "quantity",
                line: Some(number),
                message: "exceeds the open quantity".into(),
            });
            continue;
        }
        valid.push(ValidNoticeLine {
            order_line_id: current_id,
            quantity,
        });
    }
    if !errors.is_empty() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    Ok(Ok(valid))
}

fn order_status(value: &str) -> Result<OrderStatus> {
    OrderStatus::parse(value).ok_or(Error::Internal)
}

pub(crate) async fn require_open_order(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    order_id: i64,
    supplier_id: i64,
) -> Result<std::result::Result<(), Refusal>> {
    let order = client
        .query_opt(
            "SELECT status FROM supply_chain_purchasing_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND supplier_id=$4 AND NOT opening",
            &[&tenant, &company_id, &order_id, &supplier_id],
        )
        .await?;
    let Some(order) = order else {
        return Ok(Err(Refusal::OrderNotFound));
    };
    let status = order_status(order.try_get(0)?)?;
    Ok(if status.is_open_delivery() {
        Ok(())
    } else {
        Err(Refusal::OrderNotFound)
    })
}

/// Creates a draft notice for an order, from either the staff page (a
/// checked scope) or the supplier portal (its bound party). The caller has
/// already proved who may do it and locked the buying company.
pub(crate) async fn create_notice(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    supplier_id: i64,
    actor: (i64, Option<i64>),
    input: &NewDeliveryNotice,
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
    if let Err(refusal) =
        require_open_order(tx.sql(), tenant, company_id, input.order_id, supplier_id).await?
    {
        return Ok(Outcome::Refused(refusal));
    }
    let lines = match validate_notice_lines(
        tx.sql(),
        tenant,
        company_id,
        input.order_id,
        None,
        &input.lines,
    )
    .await?
    {
        Ok(lines) => lines,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let mut checks = Checks::default();
    let reference = checks.take(optional_text(
        "delivery_order_number",
        &input.reference,
        100,
    ));
    let expected_on = checks.take(date("expected_on", &input.expected_on));
    let notes = checks.take(optional_text("notes", &input.notes, 1000));
    if let Err(errors) = checks.finish() {
        return Ok(Outcome::Refused(Refusal::Invalid(errors)));
    }
    let order_id = input.order_id;
    let created = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let number: i64 = sql
                    .query_one(
                        "SELECT COALESCE(max(notice_number),0)+1 FROM supply_chain_purchasing_delivery_notices WHERE company_id=$1",
                        &[&company_id],
                    )
                    .await?
                    .get(0);
                let (actor, impersonator) = actor;
                let row = sql
                    .query_one(
                        "INSERT INTO supply_chain_purchasing_delivery_notices(tenant_id,company_id,order_id,supplier_id,notice_number,status,reference,expected_on,notes,created_by_user_id,created_by_impersonator_id,inserted_at,updated_at) \
                         VALUES($1,$2,$3,$4,$5,'draft',$6,$7::text::date,$8,$9,$10,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') \
                         RETURNING id",
                        &[&tenant, &company_id, &order_id, &supplier_id, &number, &reference, &expected_on, &notes, &actor, &impersonator],
                    )
                    .await?;
                let id: i64 = row.get(0);
                let mut changes = Vec::new();
                for line in &lines {
                    let row = sql
                        .query_one(
                            "INSERT INTO supply_chain_purchasing_delivery_notice_lines(tenant_id,company_id,notice_id,order_line_id,quantity) \
                             VALUES($1,$2,$3,$4,$5) RETURNING id",
                            &[&tenant, &company_id, &id, &line.order_line_id, &line.quantity],
                        )
                        .await?;
                    changes.push(Change {
                        kind: "supply_chain.purchasing.delivery_notice_line".into(),
                        id: row.get(0),
                        old: json!({}),
                        new: json!({"notice_id": id, "order_line_id": line.order_line_id, "quantity": line.quantity}),
                    });
                }
                let event = sql
                    .query_one(
                        "INSERT INTO supply_chain_purchasing_delivery_notice_events(tenant_id,company_id,notice_id,from_status,to_status,actor_user_id,actor_impersonator_id,occurred_at) \
                         VALUES($1,$2,$3,NULL,'draft',$4,$5,now() AT TIME ZONE 'UTC') RETURNING id",
                        &[&tenant, &company_id, &id, &actor, &impersonator],
                    )
                    .await?;
                changes.push(Change {
                    kind: "supply_chain.purchasing.delivery_notice_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"notice_id": id, "to_status": "draft"}),
                });
                changes.push(Change {
                    kind: "supply_chain.purchasing.delivery_notice".into(),
                    id,
                    old: json!({}),
                    new: json!({"notice_number": number, "order_id": order_id, "supplier_id": supplier_id, "status": "draft"}),
                });
                Ok((id, changes))
            })
        })
        .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), scope, company_id, created)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// One notice row locked for a write, with the owning facts the write needs.
pub(crate) struct LockedNotice {
    pub company_id: i64,
    pub forwarder_id: Option<i64>,
    pub order_id: i64,
    pub supplier_id: i64,
    pub version: i64,
    pub status: DeliveryStatus,
}

/// Locks one notice and applies the caller's reach: a company for staff, the
/// bound supplier or forwarder ids for the portal. Anything else is `None`,
/// which the caller answers as not found, never as another party's row.
pub(crate) async fn lock_notice(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    notice_id: i64,
    company_id: Option<i64>,
    supplier_ids: Option<&[i64]>,
    forwarder_ids: Option<&[i64]>,
) -> Result<Option<LockedNotice>> {
    let supplier: Option<Vec<i64>> = supplier_ids.map(<[i64]>::to_vec);
    let forwarder: Option<Vec<i64>> = forwarder_ids.map(<[i64]>::to_vec);
    tx.sql()
        .query_opt(
            "SELECT company_id,forwarder_id,order_id,status,supplier_id,version \
             FROM supply_chain_purchasing_delivery_notices \
             WHERE tenant_id=$1 AND id=$2 AND ($3::bigint IS NULL OR company_id=$3) \
               AND ($4::bigint[] IS NULL OR supplier_id = ANY($4)) \
               AND ($5::bigint[] IS NULL OR forwarder_id = ANY($5)) \
             FOR UPDATE",
            &[&tenant, &notice_id, &company_id, &supplier, &forwarder],
        )
        .await?
        .map(|row| -> Result<LockedNotice> {
            Ok(LockedNotice {
                company_id: row.try_get(0)?,
                forwarder_id: row.try_get(1)?,
                order_id: row.try_get(2)?,
                supplier_id: row.try_get(4)?,
                version: row.try_get(5)?,
                status: delivery_status(row.try_get::<_, String>(3)?.as_str())?,
            })
        })
        .transpose()
}

pub(crate) fn transition_refusal(status: DeliveryStatus, target: &'static str) -> Refusal {
    Refusal::InvalidTransition {
        status: status.as_str(),
        target,
    }
}
