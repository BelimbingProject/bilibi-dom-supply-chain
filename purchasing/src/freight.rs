//! Freight bills: the forwarder's charge for one assigned delivery notice.
//! A forwarder drafts and submits its own; staff accept or reject it. Private
//! to the facade, like the notice SQL.
use crate::delivery_types::{
    FreightBill, FreightChanges, FreightEvent, FreightStatus, NewFreightBill,
};
use crate::validate::in_currency;
use crate::{FieldError, Outcome, Refusal};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::str::FromStr;
use tokio_postgres::GenericClient;

pub(crate) const BILL_SELECT: &str =
    "SELECT b.id,b.company_id,b.bill_number,b.notice_id,n.notice_number,\
 b.forwarder_id,f.code,b.currency_code,b.amount,b.status,b.reference,b.notes,b.version,\
 b.submitted_at,b.decided_at,b.decision_reason,b.decided_by_user_id,b.created_by_user_id,\
 b.inserted_at,b.updated_at \
 FROM supply_chain_purchasing_freight_bills b \
 JOIN supply_chain_purchasing_delivery_notices n ON n.id=b.notice_id AND n.company_id=b.company_id \
 JOIN supply_chain_purchasing_forwarders f ON f.id=b.forwarder_id AND f.company_id=b.company_id";

fn status(value: &str) -> Result<FreightStatus> {
    FreightStatus::parse(value).ok_or(Error::Internal)
}

pub(crate) fn from_row(row: &tokio_postgres::Row) -> Result<FreightBill> {
    Ok(FreightBill {
        id: row.try_get(0)?,
        company_id: row.try_get(1)?,
        bill_number: row.try_get(2)?,
        notice_id: row.try_get(3)?,
        notice_number: row.try_get(4)?,
        forwarder_id: row.try_get(5)?,
        forwarder_code: row.try_get(6)?,
        currency_code: row.try_get(7)?,
        amount: row.try_get(8)?,
        minor_units: crate::money::DEFAULT_MINOR_UNITS,
        status: status(row.try_get::<_, String>(9)?.as_str())?,
        reference: row.try_get(10)?,
        notes: row.try_get(11)?,
        version: row.try_get(12)?,
        submitted_at: row.try_get(13)?,
        decided_at: row.try_get(14)?,
        decision_reason: row.try_get(15)?,
        decided_by_user_id: row.try_get(16)?,
        created_by_user_id: row.try_get(17)?,
        inserted_at: row.try_get(18)?,
        updated_at: row.try_get(19)?,
        events: Vec::new(),
    })
}

pub(crate) fn to_json(bill: &FreightBill) -> serde_json::Value {
    json!({
        "id": bill.id, "company_id": bill.company_id, "bill_number": bill.bill_number,
        "notice_id": bill.notice_id, "forwarder_id": bill.forwarder_id,
        "currency_code": bill.currency_code, "amount": bill.amount,
        "status": bill.status.as_str(), "reference": bill.reference, "notes": bill.notes,
        "version": bill.version, "submitted_at": bill.submitted_at,
        "decided_at": bill.decided_at, "decision_reason": bill.decision_reason,
    })
}

/// Fills each bill's history and the decimals its amount is shown with.
pub(crate) async fn complete(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    bills: &mut [FreightBill],
) -> Result<()> {
    let mut units = crate::money::MinorUnits::default();
    for bill in bills.iter_mut() {
        bill.minor_units = units.of(client, scope, &bill.currency_code).await?;
    }
    load_events(client, scope.tenant(), bills).await
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    bill_id: i64,
) -> Result<Option<FreightBill>> {
    let mut bills = client
        .query(
            &format!("{BILL_SELECT} WHERE b.tenant_id=$1 AND b.company_id=$2 AND b.id=$3"),
            &[&scope.tenant(), &company_id, &bill_id],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    complete(client, scope, &mut bills).await?;
    Ok(bills.pop())
}

pub(crate) async fn load_events(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    bills: &mut [FreightBill],
) -> Result<()> {
    if bills.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = bills.iter().map(|bill| bill.id).collect();
    let events = client
        .query(
            "SELECT bill_id,id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at \
             FROM supply_chain_purchasing_freight_bill_events WHERE tenant_id=$1 AND bill_id = ANY($2) ORDER BY id",
            &[&tenant, &ids],
        )
        .await?;
    for bill in bills.iter_mut() {
        bill.events = events
            .iter()
            .filter(|row| row.get::<_, i64>(0) == bill.id)
            .map(|row| {
                let from: Option<String> = row.try_get(2)?;
                Ok(FreightEvent {
                    id: row.try_get(1)?,
                    from_status: from.as_deref().map(status).transpose()?,
                    to_status: status(row.try_get::<_, String>(3)?.as_str())?,
                    actor_user_id: row.try_get(4)?,
                    actor_impersonator_id: row.try_get(5)?,
                    reason: row.try_get(6)?,
                    occurred_at: row.try_get(7)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
    }
    Ok(())
}

/// One bill locked for a write, with the facts the reach check needs.
pub(crate) struct LockedBill {
    pub company_id: i64,
    pub status: FreightStatus,
}

pub(crate) async fn lock(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    bill_id: i64,
    company_id: Option<i64>,
    forwarder_ids: Option<&[i64]>,
) -> Result<Option<LockedBill>> {
    let forwarder: Option<Vec<i64>> = forwarder_ids.map(<[i64]>::to_vec);
    tx.sql()
        .query_opt(
            "SELECT company_id,status FROM supply_chain_purchasing_freight_bills \
             WHERE tenant_id=$1 AND id=$2 AND ($3::bigint IS NULL OR company_id=$3) \
               AND ($4::bigint[] IS NULL OR forwarder_id = ANY($4)) FOR UPDATE",
            &[&tenant, &bill_id, &company_id, &forwarder],
        )
        .await?
        .map(|row| -> Result<LockedBill> {
            Ok(LockedBill {
                company_id: row.try_get(0)?,
                status: status(row.try_get::<_, String>(1)?.as_str())?,
            })
        })
        .transpose()
}

pub(crate) fn transition_refusal(status: FreightStatus, target: &'static str) -> Refusal {
    Refusal::InvalidTransition {
        status: status.as_str(),
        target,
    }
}

fn parse_amount(text: &str) -> std::result::Result<Decimal, FieldError> {
    let amount =
        Decimal::from_str(text.trim()).map_err(|_| FieldError::new("amount", "is invalid"))?;
    if amount < Decimal::ZERO
        || amount.scale() > 4
        || amount >= Decimal::from(10_000_000_000_000_000i64)
    {
        return Err(FieldError::new("amount", "is invalid"));
    }
    Ok(amount)
}

fn currency(value: &str) -> std::result::Result<String, FieldError> {
    let value = value.trim().to_uppercase();
    if value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_uppercase()) {
        Ok(value)
    } else {
        Err(FieldError::new("currency_code", "is invalid"))
    }
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    forwarder_id: i64,
    actor: (i64, Option<i64>),
    input: &NewFreightBill,
) -> Result<Outcome<FreightBill>> {
    let tenant = scope.tenant();
    let amount = match parse_amount(&input.amount) {
        Ok(amount) => amount,
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let mut currency_code = match currency(&input.currency_code) {
        Ok(code) => code,
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    match crate::request_approval::currencies()?
        .check(tx, scope, &currency_code)
        .await?
    {
        Ok(currency) => {
            if let Err(error) = in_currency("amount", amount, &currency.code, currency.minor_units)
            {
                return Ok(Outcome::Refused(Refusal::Invalid(vec![error])));
            }
            currency_code = currency.code;
        }
        Err(_) => {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                "currency_code",
                "is invalid",
            )])))
        }
    }
    let notice_id = input.notice_id;
    let notice = tx
        .sql()
        .query_opt(
            "SELECT status FROM supply_chain_purchasing_delivery_notices \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND forwarder_id=$4",
            &[&tenant, &company_id, &notice_id, &forwarder_id],
        )
        .await?;
    let Some(notice) = notice else {
        return Ok(Outcome::Refused(Refusal::DeliveryNotFound));
    };
    let notice_status: String = notice.get(0);
    if !matches!(notice_status.as_str(), "submitted" | "accepted") {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: match notice_status.as_str() {
                "draft" => "draft",
                "rejected" => "rejected",
                _ => "cancelled",
            },
            target: "billed",
        }));
    }
    let reference = match optional(&input.reference, 100) {
        Ok(value) => value,
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let notes = match optional(&input.notes, 1000) {
        Ok(value) => value,
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let (actor, impersonator) = actor;
    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let number: i64 = sql
                    .query_one(
                        "SELECT COALESCE(max(bill_number),0)+1 FROM supply_chain_purchasing_freight_bills WHERE company_id=$1",
                        &[&company_id],
                    )
                    .await?
                    .get(0);
                let row = sql
                    .query_one(
                        "INSERT INTO supply_chain_purchasing_freight_bills(tenant_id,company_id,notice_id,forwarder_id,bill_number,currency_code,amount,status,reference,notes,created_by_user_id,inserted_at,updated_at) \
                         VALUES($1,$2,$3,$4,$5,$6,$7,'draft',$8,$9,$10,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING id",
                        &[&tenant, &company_id, &notice_id, &forwarder_id, &number, &currency_code, &amount, &reference, &notes, &actor],
                    )
                    .await?;
                let id: i64 = row.get(0);
                let event = sql
                    .query_one(
                        "INSERT INTO supply_chain_purchasing_freight_bill_events(tenant_id,company_id,bill_id,from_status,to_status,actor_user_id,actor_impersonator_id,occurred_at) \
                         VALUES($1,$2,$3,NULL,'draft',$4,$5,now() AT TIME ZONE 'UTC') RETURNING id",
                        &[&tenant, &company_id, &id, &actor, &impersonator],
                    )
                    .await?;
                let changes = vec![
                    Change {
                        kind: "supply_chain.purchasing.freight_bill".into(),
                        id,
                        old: json!({}),
                        new: json!({"bill_number": number, "notice_id": notice_id, "forwarder_id": forwarder_id, "currency_code": currency_code, "amount": amount, "status": "draft"}),
                    },
                    Change {
                        kind: "supply_chain.purchasing.freight_bill_event".into(),
                        id: event.get(0),
                        old: json!({}),
                        new: json!({"bill_id": id, "to_status": "draft"}),
                    },
                ];
                Ok((id, changes))
            })
        })
        .await?;
    Ok(Outcome::Saved(
        get(tx.sql(), scope, company_id, id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    bill_id: i64,
    locked: &LockedBill,
    changes: &FreightChanges,
) -> Result<Outcome<FreightBill>> {
    let tenant = scope.tenant();
    if !matches!(
        locked.status,
        FreightStatus::Draft | FreightStatus::Submitted
    ) {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "edited",
        )));
    }
    let amount = changes.amount.as_deref().map(parse_amount).transpose();
    let currency_code = changes.currency_code.as_deref().map(currency).transpose();
    let (amount, currency_code) = match (amount, currency_code) {
        (Ok(amount), Ok(currency)) => (amount, currency),
        (amount, currency) => {
            let errors = [amount.err(), currency.err()]
                .into_iter()
                .flatten()
                .collect();
            return Ok(Outcome::Refused(Refusal::Invalid(errors)));
        }
    };
    let reference = changes
        .reference
        .as_deref()
        .map(|value| optional(value, 100))
        .transpose();
    let notes = changes
        .notes
        .as_deref()
        .map(|value| optional(value, 1000))
        .transpose();
    if let Some(code) = &currency_code {
        if crate::request_approval::currencies()?
            .check(tx, scope, code)
            .await?
            .is_err()
        {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                "currency_code",
                "is invalid",
            )])));
        }
    }
    if amount.is_some() || currency_code.is_some() {
        let Some(bill) = get(tx.sql(), scope, locked.company_id, bill_id).await? else {
            return Err(Error::Internal);
        };
        let code = currency_code.as_deref().unwrap_or(&bill.currency_code);
        let units = crate::money::MinorUnits::default()
            .of(tx.sql(), scope, code)
            .await?;
        if let Err(error) = in_currency("amount", amount.unwrap_or(bill.amount), code, units) {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![error])));
        }
    }
    let (Ok(reference), Ok(notes)) = (reference, notes) else {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "text",
            "is too long",
        )])));
    };
    let company_id = locked.company_id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{BILL_SELECT} WHERE b.tenant_id=$1 AND b.company_id=$2 AND b.id=$3"),
                    &[&tenant, &company_id, &bill_id],
                )
                .await?;
            let before = from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_freight_bills SET \
                   currency_code=COALESCE($3,currency_code), amount=COALESCE($4,amount), \
                   reference=CASE WHEN $5 THEN $6 ELSE reference END, \
                   notes=CASE WHEN $7 THEN $8 ELSE notes END, version=version+1, \
                   updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$9 AND status IN ('draft','submitted')",
                &[
                    &tenant,
                    &company_id,
                    &currency_code,
                    &amount,
                    &reference.is_some(),
                    &reference,
                    &notes.is_some(),
                    &notes,
                    &bill_id,
                ],
            )
            .await?;
            let after = sql
                .query_one(
                    &format!("{BILL_SELECT} WHERE b.tenant_id=$1 AND b.company_id=$2 AND b.id=$3"),
                    &[&tenant, &company_id, &bill_id],
                )
                .await?;
            let after = from_row(&after)?;
            let change = Change {
                kind: "supply_chain.purchasing.freight_bill".into(),
                id: bill_id,
                old: to_json(&before),
                new: to_json(&after),
            };
            Ok(((), vec![change]))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get(tx.sql(), scope, locked.company_id, bill_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    bill_id: i64,
    locked: &LockedBill,
    actor: (i64, Option<i64>),
) -> Result<Outcome<FreightBill>> {
    let tenant = scope.tenant();
    if locked.status != FreightStatus::Draft {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "submitted",
        )));
    }
    let company_id = locked.company_id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{BILL_SELECT} WHERE b.tenant_id=$1 AND b.company_id=$2 AND b.id=$3"),
                    &[&tenant, &company_id, &bill_id],
                )
                .await?;
            let before = from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_freight_bills SET status='submitted', \
                   submitted_at=now() AT TIME ZONE 'UTC', version=version+1, \
                   updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status='draft'",
                &[&tenant, &company_id, &bill_id],
            )
            .await?;
            let (actor, impersonator) = actor;
            let event = sql
                .query_one(
                    "INSERT INTO supply_chain_purchasing_freight_bill_events(tenant_id,company_id,bill_id,from_status,to_status,actor_user_id,actor_impersonator_id,occurred_at) \
                     VALUES($1,$2,$3,'draft','submitted',$4,$5,now() AT TIME ZONE 'UTC') RETURNING id",
                    &[&tenant, &company_id, &bill_id, &actor, &impersonator],
                )
                .await?;
            let changes = vec![
                Change {
                    kind: "supply_chain.purchasing.freight_bill".into(),
                    id: bill_id,
                    old: to_json(&before),
                    new: json!({"status": "submitted"}),
                },
                Change {
                    kind: "supply_chain.purchasing.freight_bill_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"bill_id": bill_id, "from_status": "draft", "to_status": "submitted"}),
                },
            ];
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get(tx.sql(), scope, locked.company_id, bill_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn decide(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    bill_id: i64,
    locked: &LockedBill,
    accept: bool,
    reason: Option<&str>,
    actor: (i64, Option<i64>),
) -> Result<Outcome<FreightBill>> {
    let tenant = scope.tenant();
    if locked.status != FreightStatus::Submitted {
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
    let company_id = locked.company_id;
    let target = if accept { "accepted" } else { "rejected" };
    let reason = reason.map(str::to_owned);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let before = sql
                .query_one(
                    &format!("{BILL_SELECT} WHERE b.tenant_id=$1 AND b.company_id=$2 AND b.id=$3"),
                    &[&tenant, &company_id, &bill_id],
                )
                .await?;
            let before = from_row(&before)?;
            sql.execute(
                "UPDATE supply_chain_purchasing_freight_bills SET status=$3, \
                   decided_at=now() AT TIME ZONE 'UTC', decision_reason=$4, decided_by_user_id=$5, \
                   version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$6 AND status='submitted'",
                &[&tenant, &company_id, &target, &reason, &actor.0, &bill_id],
            )
            .await?;
            let event = sql
                .query_one(
                    "INSERT INTO supply_chain_purchasing_freight_bill_events(tenant_id,company_id,bill_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at) \
                     VALUES($1,$2,$3,'submitted',$4,$5,$6,$7,now() AT TIME ZONE 'UTC') RETURNING id",
                    &[&tenant, &company_id, &bill_id, &target, &actor.0, &actor.1, &reason],
                )
                .await?;
            let changes = vec![
                Change {
                    kind: "supply_chain.purchasing.freight_bill".into(),
                    id: bill_id,
                    old: to_json(&before),
                    new: json!({"status": target, "decision_reason": reason}),
                },
                Change {
                    kind: "supply_chain.purchasing.freight_bill_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"bill_id": bill_id, "from_status": "submitted", "to_status": target}),
                },
            ];
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        get(tx.sql(), scope, locked.company_id, bill_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

fn optional(text: &str, max: usize) -> std::result::Result<Option<String>, FieldError> {
    let text = text.trim();
    if text.chars().count() > max {
        return Err(FieldError::new("text", "is too long"));
    }
    Ok((!text.is_empty()).then(|| text.to_owned()))
}
