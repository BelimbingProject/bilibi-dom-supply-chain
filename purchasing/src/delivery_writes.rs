//! The delivery notice's writes: a supplier edits, submits and cancels its
//! own draft; staff accept or reject a submitted one, assign its forwarder and
//! keep its delivery note. The caller locks the notice first (`delivery`).
use crate::delivery::{
    get_notice, lock_notice, notice_from_row, notice_json, transition_refusal,
    validate_notice_lines, LockedNotice, NOTICE_SELECT,
};
use crate::delivery_types::{DeliveryChanges, DeliveryNotice, DeliveryStatus};
use crate::validate::{date, optional_text, Checks};
use crate::{FieldError, Outcome, Refusal};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;

/// Changes a draft notice's header and, when given, replaces its lines. The
/// notice was locked by [`lock_notice`], so its status cannot change under us.
pub(crate) async fn update_notice(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice_id: i64,
    locked: &LockedNotice,
    changes: &DeliveryChanges,
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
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
        get_notice(tx.sql(), scope, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Moves a draft notice to submitted, recording its history row.
pub(crate) async fn submit_notice(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice_id: i64,
    locked: &LockedNotice,
    actor: (i64, Option<i64>),
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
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
    // Other drafts may have taken the open quantity since this one was
    // written: the cap is decided again at submit, under the company lock.
    let lines: Vec<crate::delivery_types::NewDeliveryLine> = tx
        .sql()
        .query(
            "SELECT order_line_id, quantity::text FROM supply_chain_purchasing_delivery_notice_lines \
             WHERE tenant_id=$1 AND notice_id=$2 ORDER BY id",
            &[&tenant, &notice_id],
        )
        .await?
        .iter()
        .map(|row| crate::delivery_types::NewDeliveryLine {
            order_line_id: row.get(0),
            quantity: row.get(1),
        })
        .collect();
    if let Err(refusal) = validate_notice_lines(
        tx.sql(),
        tenant,
        locked.company_id,
        locked.order_id,
        Some(notice_id),
        &lines,
    )
    .await?
    {
        return Ok(Outcome::Refused(refusal));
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
        get_notice(tx.sql(), scope, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// A supplier withdraws its own draft notice. Nothing is deleted: the notice
/// and its history stay, marked cancelled.
pub(crate) async fn cancel_notice(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice_id: i64,
    locked: &LockedNotice,
    actor: (i64, Option<i64>),
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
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
        get_notice(tx.sql(), scope, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Staff accept or reject a submitted notice, with the reason a rejection
/// needs.
pub(crate) async fn decide_notice(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice_id: i64,
    locked: &LockedNotice,
    accept: bool,
    reason: Option<&str>,
    actor: (i64, Option<i64>),
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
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
        get_notice(tx.sql(), scope, locked.company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Staff assign the forwarder that will carry a notice.
pub(crate) async fn assign_forwarder(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    notice_id: i64,
    forwarder_id: i64,
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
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
        get_notice(tx.sql(), scope, company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

/// Sets (or clears) the delivery-note asset a supplier uploaded. The asset
/// itself is stored by Media; this row is the only reference to it.
pub(crate) async fn set_delivery_note(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice_id: i64,
    locked: &LockedNotice,
    asset_id: Option<i64>,
) -> Result<Outcome<DeliveryNotice>> {
    let tenant = scope.tenant();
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
        get_notice(tx.sql(), scope, company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}
