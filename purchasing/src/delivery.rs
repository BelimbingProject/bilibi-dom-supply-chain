//! Forwarders, delivery notices and freight bills: the tables' SQL, the
//! reads, and the writes both the staff page and the supplier/forwarder
//! portal call. Private to the facade; the types are in `delivery_types`.
//!
//! Every read carries the tenant predicate. A portal caller's rows are
//! further limited to the party ids its `PortalScope` binds (see
//! `delivery_portal`), and a staff caller to the one company it authorized.
use crate::delivery_types::{
    DeliveryChanges, DeliveryEvent, DeliveryLine, DeliveryNotice, DeliveryQuery, DeliveryStatus,
    NewDeliveryLine, NewDeliveryNotice,
};
use crate::validate::{date, optional_text, Checks, INVALID};
use crate::{FieldError, Outcome, Refusal};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;
use tokio_postgres::{GenericClient, Row};

// ---------------------------------------------------------------------------
// Delivery notices

pub(crate) const NOTICE_SELECT: &str = "SELECT n.id,n.company_id,n.notice_number,n.order_id,o.order_number,\
 n.supplier_id,s.code,n.forwarder_id,f.code,f.name,n.status,n.reference,\
 to_char(n.expected_on,'YYYY-MM-DD'),n.notes,n.delivery_note_asset_id,n.version,n.submitted_at,\
 n.decided_at,n.decision_reason,n.decided_by_user_id,n.created_by_user_id,\
 n.created_by_impersonator_id,n.inserted_at,n.updated_at \
 FROM supply_chain_purchasing_delivery_notices n \
 JOIN supply_chain_purchasing_orders o ON o.id=n.order_id AND o.company_id=n.company_id \
 JOIN supply_chain_purchasing_suppliers s ON s.id=n.supplier_id AND s.company_id=n.company_id \
 LEFT JOIN supply_chain_purchasing_forwarders f ON f.id=n.forwarder_id AND f.company_id=n.company_id";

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
        forwarder_id: row.try_get(7)?,
        forwarder_code: row.try_get(8)?,
        forwarder_name: row.try_get(9)?,
        status: delivery_status(row.try_get::<_, String>(10)?.as_str())?,
        reference: row.try_get(11)?,
        expected_on: row.try_get(12)?,
        notes: row.try_get(13)?,
        delivery_note_asset_id: row.try_get(14)?,
        version: row.try_get(15)?,
        submitted_at: row.try_get(16)?,
        decided_at: row.try_get(17)?,
        decision_reason: row.try_get(18)?,
        decided_by_user_id: row.try_get(19)?,
        created_by_user_id: row.try_get(20)?,
        created_by_impersonator_id: row.try_get(21)?,
        inserted_at: row.try_get(22)?,
        updated_at: row.try_get(23)?,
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
        "delivery_note_asset_id": notice.delivery_note_asset_id, "version": notice.version,
        "submitted_at": notice.submitted_at, "decided_at": notice.decided_at,
        "decision_reason": notice.decision_reason,
    })
}

/// Attaches lines, history and bills to notice headers, in a few reads for
/// the whole page rather than a round trip per row.
pub(crate) async fn load_notice_details(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    notices: &mut [DeliveryNotice],
) -> Result<()> {
    if notices.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = notices.iter().map(|notice| notice.id).collect();
    let lines = client
        .query(
            "SELECT l.notice_id,l.id,l.order_line_id,ol.line_number,ol.description,ol.unit,\
             ol.quantity,ol.received_quantity,\
             COALESCE((SELECT sum(other.quantity) FROM supply_chain_purchasing_delivery_notice_lines other \
               JOIN supply_chain_purchasing_delivery_notices onotice ON onotice.id=other.notice_id AND onotice.company_id=other.company_id \
               WHERE other.order_line_id=l.order_line_id AND other.company_id=l.company_id \
                 AND other.notice_id<>l.notice_id AND onotice.status IN ('submitted','accepted')),0),\
             l.quantity \
             FROM supply_chain_purchasing_delivery_notice_lines l \
             JOIN supply_chain_purchasing_order_lines ol ON ol.id=l.order_line_id AND ol.company_id=l.company_id \
             WHERE l.tenant_id=$1 AND l.notice_id = ANY($2) ORDER BY l.notice_id, ol.line_number",
            &[&tenant, &ids],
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
                "{} WHERE b.tenant_id=$1 AND b.notice_id = ANY($2) ORDER BY b.id",
                crate::freight::BILL_SELECT
            ),
            &[&tenant, &ids],
        )
        .await?
        .iter()
        .map(crate::freight::from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::freight::load_events(client, tenant, &mut bills).await?;
    for notice in notices.iter_mut() {
        notice.lines = lines
            .iter()
            .filter(|row| row.get::<_, i64>(0) == notice.id)
            .map(|row| {
                let ordered: Decimal = row.try_get(6)?;
                let received: Decimal = row.try_get(7)?;
                let elsewhere: Decimal = row.try_get(8)?;
                let open = ordered - received - elsewhere;
                Ok(DeliveryLine {
                    id: row.try_get(1)?,
                    order_line_id: row.try_get(2)?,
                    line_number: row.try_get(3)?,
                    description: row.try_get(4)?,
                    unit: row.try_get(5)?,
                    ordered,
                    received,
                    noticed_elsewhere: elsewhere,
                    open: if open < Decimal::ZERO {
                        Decimal::ZERO
                    } else {
                        open
                    },
                    quantity: row.try_get(9)?,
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

pub(crate) async fn list_notices(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    query: DeliveryQuery,
) -> Result<Vec<DeliveryNotice>> {
    let status = query.status.map(DeliveryStatus::as_str);
    let mut notices = client
        .query(
            &format!(
                "{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 \
                 AND ($3::text IS NULL OR n.status=$3) AND ($4::bigint IS NULL OR n.order_id=$4) \
                 ORDER BY n.notice_number DESC LIMIT $5"
            ),
            &[&tenant, &company_id, &status, &query.order_id, &query.limit],
        )
        .await?
        .iter()
        .map(notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    load_notice_details(client, tenant, &mut notices).await?;
    Ok(notices)
}

pub(crate) async fn get_notice(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    let mut notices = client
        .query(
            &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
            &[&tenant, &company_id, &notice_id],
        )
        .await?
        .iter()
        .map(notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    load_notice_details(client, tenant, &mut notices).await?;
    Ok(notices.pop())
}

/// The 1-based line number of each input line that breaks a rule, so a
/// refusal can name it.
fn parse_quantity(line: usize, text: &str) -> std::result::Result<Decimal, FieldError> {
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

struct ValidNoticeLine {
    order_line_id: i64,
    quantity: Decimal,
}

/// Checks the notice's lines against the order's current lines and the open
/// quantity each still has: ordered, minus received, minus what other open
/// notices claim. `notice_id` is the notice being edited (a draft, so it
/// claims nothing) or `None` for a new one.
async fn validate_notice_lines(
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
    let mut seen: Vec<i64> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        if line.order_line_id < 1 || seen.contains(&line.order_line_id) {
            errors.push(FieldError {
                field: "line",
                line: Some(number),
                message: INVALID.into(),
            });
            continue;
        }
        seen.push(line.order_line_id);
        let quantity = match parse_quantity(number, &line.quantity) {
            Ok(quantity) => quantity,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let Some(row) = client
            .query_opt(
                "SELECT ol.quantity, ol.received_quantity \
                   - COALESCE((SELECT sum(l.quantity) FROM supply_chain_purchasing_delivery_notice_lines l \
                      JOIN supply_chain_purchasing_delivery_notices n ON n.id=l.notice_id AND n.company_id=l.company_id \
                      WHERE l.order_line_id=ol.id AND l.company_id=ol.company_id \
                        AND n.status IN ('submitted','accepted') AND ($3::bigint IS NULL OR n.id<>$3)),0) \
                 FROM supply_chain_purchasing_order_lines ol \
                 JOIN supply_chain_purchasing_orders o ON o.id=ol.order_id AND o.company_id=ol.company_id \
                 WHERE ol.tenant_id=$1 AND ol.company_id=$2 AND ol.id=$4 AND ol.order_id=$5 \
                   AND ol.superseded_by_amendment_id IS NULL",
                &[&tenant, &company_id, &notice_id, &line.order_line_id, &order_id],
            )
            .await?
        else {
            errors.push(FieldError {
                field: "line",
                line: Some(number),
                message: INVALID.into(),
            });
            continue;
        };
        let ordered: Decimal = row.try_get(0)?;
        let received: Decimal = row.try_get(1)?;
        let open = ordered - received;
        if quantity > open {
            errors.push(FieldError {
                field: "quantity",
                line: Some(number),
                message: "exceeds the open quantity".into(),
            });
            continue;
        }
        valid.push(ValidNoticeLine {
            order_line_id: line.order_line_id,
            quantity,
        });
    }
    if !errors.is_empty() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    Ok(Ok(valid))
}

/// Creates a draft notice for an order, from either the staff page (a
/// checked scope) or the supplier portal (its bound party). The caller has
/// already proved who may do it and locked the buying company.
pub(crate) async fn create_notice(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    supplier_id: i64,
    actor: (i64, Option<i64>),
    input: &NewDeliveryNotice,
) -> Result<Outcome<DeliveryNotice>> {
    let order = tx
        .sql()
        .query_opt(
            "SELECT status FROM supply_chain_purchasing_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND supplier_id=$4",
            &[&tenant, &company_id, &input.order_id, &supplier_id],
        )
        .await?;
    let Some(order) = order else {
        return Ok(Outcome::Refused(Refusal::OrderNotFound));
    };
    let status: String = order.get(0);
    if !matches!(status.as_str(), "sent" | "partially_received") {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: match status.as_str() {
                "draft" => "draft",
                "submitted" => "submitted",
                "approved" => "approved",
                "closed" => "closed",
                "cancelled" => "cancelled",
                _ => "partially received",
            },
            target: "noticed",
        }));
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
    let reference = checks.take(optional_text("reference", &input.reference, 100));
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
        get_notice(tx.sql(), tenant, company_id, created)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// One notice row locked for a write, with the owning facts the write needs.
pub(crate) struct LockedNotice {
    pub company_id: i64,
    pub forwarder_id: Option<i64>,
    pub order_id: i64,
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
            "SELECT company_id,forwarder_id,order_id,status \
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

/// Changes a draft notice's header and, when given, replaces its lines. The
/// notice was locked by [`lock_notice`], so its status cannot change under us.
pub(crate) async fn update_notice(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    notice_id: i64,
    locked: &LockedNotice,
    changes: &DeliveryChanges,
) -> Result<Outcome<DeliveryNotice>> {
    if locked.status != DeliveryStatus::Draft {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "edited",
        )));
    }
    let lines = match &changes.lines {
        Some(lines) => match validate_notice_lines(
            tx.sql(),
            tenant,
            locked.company_id,
            locked.order_id,
            Some(notice_id),
            lines,
        )
        .await?
        {
            Ok(lines) => Some(lines),
            Err(refusal) => return Ok(Outcome::Refused(refusal)),
        },
        None => None,
    };
    let mut checks = Checks::default();
    let reference = changes
        .reference
        .as_deref()
        .map(|value| checks.take(optional_text("reference", value, 100)));
    let expected_on = changes
        .expected_on
        .as_deref()
        .map(|value| checks.take(date("expected_on", value)));
    let notes = changes
        .notes
        .as_deref()
        .map(|value| checks.take(optional_text("notes", value, 1000)));
    if let Err(errors) = checks.finish() {
        return Ok(Outcome::Refused(Refusal::Invalid(errors)));
    }
    let company_id = locked.company_id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let before = notice_from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices SET \
                   reference=CASE WHEN $3 THEN $4 ELSE reference END, \
                   expected_on=CASE WHEN $5 THEN $6::text::date ELSE expected_on END, \
                   notes=CASE WHEN $7 THEN $8 ELSE notes END, \
                   version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$9 AND status='draft'",
                &[
                    &tenant, &company_id, &reference.is_some(), &reference,
                    &expected_on.is_some(), &expected_on,
                    &notes.is_some(), &notes, &notice_id,
                ],
            )
            .await?;
            let mut changes = Vec::new();
            if let Some(lines) = lines {
                let removed = sql
                    .query(
                        "DELETE FROM supply_chain_purchasing_delivery_notice_lines \
                         WHERE tenant_id=$1 AND notice_id=$2 \
                         RETURNING id,order_line_id,quantity",
                        &[&tenant, &notice_id],
                    )
                    .await?;
                for row in removed {
                    changes.push(Change {
                        kind: "supply_chain.purchasing.delivery_notice_line".into(),
                        id: row.get(0),
                        old: json!({
                            "notice_id": notice_id,
                            "order_line_id": row.get::<_, i64>(1),
                            "quantity": row.get::<_, Decimal>(2),
                        }),
                        new: json!({}),
                    });
                }
                for line in lines {
                    let row = sql
                        .query_one(
                            "INSERT INTO supply_chain_purchasing_delivery_notice_lines(tenant_id,company_id,notice_id,order_line_id,quantity) \
                             VALUES($1,$2,$3,$4,$5) RETURNING id",
                            &[&tenant, &company_id, &notice_id, &line.order_line_id, &line.quantity],
                        )
                        .await?;
                    changes.push(Change {
                        kind: "supply_chain.purchasing.delivery_notice_line".into(),
                        id: row.get(0),
                        old: json!({}),
                        new: json!({"notice_id": notice_id, "order_line_id": line.order_line_id, "quantity": line.quantity}),
                    });
                }
            }
            let after = sql
                .query_one(
                    &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let after = notice_from_row(&after)?;
            changes.push(Change {
                kind: "supply_chain.purchasing.delivery_notice".into(),
                id: notice_id,
                old: notice_json(&before),
                new: notice_json(&after),
            });
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), tenant, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Moves a draft notice to submitted, recording its history row.
pub(crate) async fn submit_notice(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    notice_id: i64,
    locked: &LockedNotice,
    actor: (i64, Option<i64>),
) -> Result<Outcome<DeliveryNotice>> {
    if locked.status != DeliveryStatus::Draft {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "submitted",
        )));
    }
    let unlined: i64 = tx
        .sql()
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_delivery_notice_lines WHERE tenant_id=$1 AND notice_id=$2",
            &[&tenant, &notice_id],
        )
        .await?
        .get(0);
    if unlined == 0 {
        return Ok(Outcome::Refused(Refusal::NoLines));
    }
    let company_id = locked.company_id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let before = notice_from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices SET status='submitted', \
                   submitted_at=now() AT TIME ZONE 'UTC', version=version+1, \
                   updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status='draft'",
                &[&tenant, &company_id, &notice_id],
            )
            .await?;
            let (actor, impersonator) = actor;
            let event = sql
                .query_one(
                    "INSERT INTO supply_chain_purchasing_delivery_notice_events(tenant_id,company_id,notice_id,from_status,to_status,actor_user_id,actor_impersonator_id,occurred_at) \
                     VALUES($1,$2,$3,'draft','submitted',$4,$5,now() AT TIME ZONE 'UTC') RETURNING id",
                    &[&tenant, &company_id, &notice_id, &actor, &impersonator],
                )
                .await?;
            let changes = vec![
                Change {
                    kind: "supply_chain.purchasing.delivery_notice".into(),
                    id: notice_id,
                    old: notice_json(&before),
                    new: json!({"status": "submitted", "submitted_at": "now"}),
                },
                Change {
                    kind: "supply_chain.purchasing.delivery_notice_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"notice_id": notice_id, "from_status": "draft", "to_status": "submitted"}),
                },
            ];
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), tenant, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// A supplier withdraws its own draft notice. Nothing is deleted: the notice
/// and its history stay, marked cancelled.
pub(crate) async fn cancel_notice(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    notice_id: i64,
    locked: &LockedNotice,
    actor: (i64, Option<i64>),
) -> Result<Outcome<DeliveryNotice>> {
    if locked.status != DeliveryStatus::Draft {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "cancelled",
        )));
    }
    let company_id = locked.company_id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let before = notice_from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices SET status='cancelled', \
                   version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status='draft'",
                &[&tenant, &company_id, &notice_id],
            )
            .await?;
            let (actor, impersonator) = actor;
            let event = sql
                .query_one(
                    "INSERT INTO supply_chain_purchasing_delivery_notice_events(tenant_id,company_id,notice_id,from_status,to_status,actor_user_id,actor_impersonator_id,occurred_at) \
                     VALUES($1,$2,$3,'draft','cancelled',$4,$5,now() AT TIME ZONE 'UTC') RETURNING id",
                    &[&tenant, &company_id, &notice_id, &actor, &impersonator],
                )
                .await?;
            let changes = vec![
                Change {
                    kind: "supply_chain.purchasing.delivery_notice".into(),
                    id: notice_id,
                    old: notice_json(&before),
                    new: json!({"status": "cancelled"}),
                },
                Change {
                    kind: "supply_chain.purchasing.delivery_notice_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"notice_id": notice_id, "from_status": "draft", "to_status": "cancelled"}),
                },
            ];
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), tenant, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Staff accept or reject a submitted notice, with the reason a rejection
/// needs.
pub(crate) async fn decide_notice(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    notice_id: i64,
    locked: &LockedNotice,
    accept: bool,
    reason: Option<&str>,
    actor: (i64, Option<i64>),
) -> Result<Outcome<DeliveryNotice>> {
    if locked.status != DeliveryStatus::Submitted {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            if accept { "accepted" } else { "rejected" },
        )));
    }
    if !accept && reason.is_none_or(|reason| reason.trim().is_empty()) {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "reason",
            "can't be blank",
        )])));
    }
    if reason.is_some_and(|reason| reason.chars().count() > 1000) {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "reason",
            "is too long",
        )])));
    }
    let company_id = locked.company_id;
    let target = if accept { "accepted" } else { "rejected" };
    let reason = reason.map(str::to_owned);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let before = notice_from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices SET status=$3, \
                   decided_at=now() AT TIME ZONE 'UTC', decision_reason=$4, decided_by_user_id=$5, \
                   version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$6 AND status='submitted'",
                &[&tenant, &company_id, &target, &reason, &actor.0, &notice_id],
            )
            .await?;
            let event = sql
                .query_one(
                    "INSERT INTO supply_chain_purchasing_delivery_notice_events(tenant_id,company_id,notice_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at) \
                     VALUES($1,$2,$3,'submitted',$4,$5,$6,$7,now() AT TIME ZONE 'UTC') RETURNING id",
                    &[&tenant, &company_id, &notice_id, &target, &actor.0, &actor.1, &reason],
                )
                .await?;
            let changes = vec![
                Change {
                    kind: "supply_chain.purchasing.delivery_notice".into(),
                    id: notice_id,
                    old: notice_json(&before),
                    new: json!({"status": target, "decision_reason": reason}),
                },
                Change {
                    kind: "supply_chain.purchasing.delivery_notice_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"notice_id": notice_id, "from_status": "submitted", "to_status": target}),
                },
            ];
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), tenant, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Staff assign the forwarder that will carry a notice.
pub(crate) async fn assign_forwarder(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    notice_id: i64,
    forwarder_id: i64,
) -> Result<Outcome<DeliveryNotice>> {
    let Some(forwarder) =
        crate::forwarders::get(tx.sql(), tenant, company_id, forwarder_id).await?
    else {
        return Ok(Outcome::Refused(Refusal::ForwarderNotFound));
    };
    if !forwarder.active {
        return Ok(Outcome::Refused(Refusal::ForwarderInactive));
    }
    let Some(locked) = lock_notice(tx, tenant, notice_id, Some(company_id), None, None).await?
    else {
        return Ok(Outcome::Refused(Refusal::DeliveryNotFound));
    };
    if matches!(
        locked.status,
        DeliveryStatus::Cancelled | DeliveryStatus::Rejected
    ) {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "assigned",
        )));
    }
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!(
                        "{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"
                    ),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let before = notice_from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices SET forwarder_id=$3, \
                   version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$4",
                &[&tenant, &company_id, &forwarder_id, &notice_id],
            )
            .await?;
            let change = Change {
                kind: "supply_chain.purchasing.delivery_notice".into(),
                id: notice_id,
                old: notice_json(&before),
                new: json!({"forwarder_id": forwarder_id}),
            };
            Ok(((), vec![change]))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), tenant, company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Sets (or clears) the delivery-note asset a supplier uploaded. The asset
/// itself is stored by Media; this row is the only reference to it.
pub(crate) async fn set_delivery_note(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    notice_id: i64,
    locked: &LockedNotice,
    asset_id: Option<i64>,
) -> Result<Outcome<DeliveryNotice>> {
    if locked.status != DeliveryStatus::Draft {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "edited",
        )));
    }
    let company_id = locked.company_id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!(
                        "{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"
                    ),
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
            let before = notice_from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices SET delivery_note_asset_id=$3, \
                   version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$4 AND status='draft'",
                &[&tenant, &company_id, &asset_id, &notice_id],
            )
            .await?;
            let change = Change {
                kind: "supply_chain.purchasing.delivery_notice".into(),
                id: notice_id,
                old: notice_json(&before),
                new: json!({"delivery_note_asset_id": asset_id}),
            };
            Ok(((), vec![change]))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get_notice(tx.sql(), tenant, company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}
