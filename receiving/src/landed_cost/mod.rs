//! Landed cost lifecycle writes and durable v1 events.
//!
//! All writes run inside the caller's `MutationTransaction` under Core
//! Company's writable lock. Posting computes exact per-line allocations,
//! freezes the landed cost and publishes one durable event per allocated
//! receipt line on subject `order:<order_id>` so Inventory valuation and
//! Payables can consume landed cost impacts without cross-domain coupling.
pub(crate) mod allocate;
pub(crate) mod records;
pub mod types;

pub(crate) use allocate::currency_units;
pub(crate) use records::{get, has_active_for_receipt, list, receipt_line_summaries};

use crate::records::change;
use crate::validate::{self, Checks};
use crate::{FieldError, Outcome, ReceiptKind, ReceiptStatus, Receiving, Refusal};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_events::NewEvent;
use bilibi_tenancy::Scope;
use records::{
    charge_json, charge_row, header_json, header_row, insert_allocation, insert_event,
    insert_receipt_link, CHARGE, HEADER,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::Transaction;
use types::*;

pub const LANDED_COST_POSTED: &str = "supply_chain/receiving.landed_cost_posted";
pub const LANDED_COST_REVERSED: &str = "supply_chain/receiving.landed_cost_reversed";

macro_rules! refuse {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(reason) => return Ok(Outcome::Refused(reason)),
        }
    };
}

fn validate_currency(field: &'static str, raw: &str) -> std::result::Result<String, FieldError> {
    let code = raw.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Err(FieldError::new(field, "can't be blank"));
    }
    if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(code)
    } else {
        Err(FieldError::new(field, "has invalid format"))
    }
}

struct ValidCharge {
    description: String,
    charge_type: Option<String>,
    supplier_id: Option<i64>,
    reference: Option<String>,
    currency_code: String,
    amount: Decimal,
    allocation_method: AllocationMethod,
}

async fn validate_receipts(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    receipt_ids: &[i64],
) -> Result<std::result::Result<Vec<crate::Receipt>, Refusal>> {
    if receipt_ids.is_empty() {
        return Ok(Err(Refusal::Invalid(vec![FieldError::new(
            "receipt_ids",
            "must name at least one posted goods receipt",
        )])));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(receipt_ids.len());
    for &rid in receipt_ids {
        if !seen.insert(rid) {
            continue;
        }
        let Some(r) = crate::records::get(sql, tenant, company, rid, false).await? else {
            return Ok(Err(Refusal::ReceiptNotEligibleForLandedCost(rid)));
        };
        if r.kind != ReceiptKind::Receipt
            || r.status != ReceiptStatus::Posted
            || r.reversed_by_receipt_id.is_some()
        {
            return Ok(Err(Refusal::ReceiptNotEligibleForLandedCost(rid)));
        }
        // Inventory never saw this receipt, so it has no stock to revalue.
        if r.opening {
            return Ok(Err(Refusal::OpeningReceiptLandedCost(r.receipt_number)));
        }
        out.push(r);
    }
    Ok(Ok(out))
}

async fn check_supplier(
    service: &Receiving,
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    supplier_id: Option<i64>,
    line: Option<usize>,
    seen: &mut HashMap<i64, bool>,
) -> Result<std::result::Result<(), FieldError>> {
    let Some(sid) = supplier_id else {
        return Ok(Ok(()));
    };
    let invalid = || FieldError {
        field: "supplier_id",
        line,
        message: "is not a supplier of this company".into(),
    };
    if sid < 1 {
        return Ok(Err(invalid()));
    }
    let exists = match seen.get(&sid).copied() {
        Some(v) => v,
        None => {
            let v = service
                .purchasing
                .get_supplier_on(tx.sql(), scope, company, sid)
                .await?
                .is_some();
            seen.insert(sid, v);
            v
        }
    };
    Ok(if exists { Ok(()) } else { Err(invalid()) })
}

pub(crate) async fn create(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    input: &NewLandedCost,
) -> Result<Outcome<LandedCost>> {
    let _receipts =
        refuse!(validate_receipts(tx.sql(), scope.tenant(), company, &input.receipt_ids).await?);
    if input.charges.is_empty() {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "charges",
            "must include at least one charge",
        )])));
    }
    let mut checks = Checks::default();
    let effective_on = input
        .effective_on
        .as_deref()
        .map(|d| checks.take(validate::date("effective_on", d)));
    let currency_code = checks.take(validate_currency("currency_code", &input.currency_code));
    let reference = checks.take(validate::text("reference", &input.reference, 100, false));
    let notes = checks.take(validate::text("notes", &input.notes, 1000, false));

    let mut valid_charges = Vec::with_capacity(input.charges.len());
    for (idx, c) in input.charges.iter().enumerate() {
        let line_no = idx + 1;
        let desc = checks.take(
            validate::text("description", &c.description, 500, true)
                .map(|v| v.unwrap_or_default())
                .map_err(|mut e| {
                    e.line = Some(line_no);
                    e
                }),
        );
        let charge_type = checks.take(
            validate::text("charge_type", &c.charge_type, 100, false).map_err(|mut e| {
                e.line = Some(line_no);
                e
            }),
        );
        let cref = checks.take(
            validate::text("reference", &c.reference, 100, false).map_err(|mut e| {
                e.line = Some(line_no);
                e
            }),
        );
        let raw_cc = if c.currency_code.trim().is_empty() {
            &currency_code
        } else {
            &c.currency_code
        };
        let cc = checks.take(validate_currency("currency_code", raw_cc).map_err(|mut e| {
            e.line = Some(line_no);
            e
        }));
        let amount = checks.take(
            validate::number("amount", &c.amount, false)
                .and_then(|n| {
                    if n <= Decimal::ZERO {
                        Err(FieldError {
                            field: "amount",
                            line: Some(line_no),
                            message: "must be greater than 0".into(),
                        })
                    } else {
                        Ok(n)
                    }
                })
                .map_err(|mut e| {
                    e.line = Some(line_no);
                    e
                }),
        );
        let method = if c.allocation_method.trim().is_empty() {
            AllocationMethod::Value
        } else {
            match AllocationMethod::parse(&c.allocation_method) {
                Some(m) => m,
                None => {
                    checks.take(Err::<(), _>(FieldError {
                        field: "allocation_method",
                        line: Some(line_no),
                        message: "is invalid".into(),
                    }));
                    AllocationMethod::Value
                }
            }
        };
        valid_charges.push(ValidCharge {
            description: desc,
            charge_type,
            supplier_id: c.supplier_id,
            reference: cref,
            currency_code: cc,
            amount,
            allocation_method: method,
        });
    }
    refuse!(checks.finish());

    if let Err(r) = service.currencies.check(tx, scope, &currency_code).await? {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "currency_code",
            r.message(),
        )])));
    }
    for (idx, c) in valid_charges.iter().enumerate() {
        if c.currency_code != currency_code {
            if let Err(r) = service
                .currencies
                .check(tx, scope, &c.currency_code)
                .await?
            {
                return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError {
                    field: "currency_code",
                    line: Some(idx + 1),
                    message: r.message().into(),
                }])));
            }
        }
        let units = currency_units(tx.sql(), &service.currencies, scope, &c.currency_code).await?;
        if c.amount.round_dp(units) != c.amount {
            let (typed, code) = (c.amount.normalize(), &c.currency_code);
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError {
                field: "amount",
                line: Some(idx + 1),
                message: match units {
                    0 => format!("{typed} must be a whole number in {code}"),
                    1 => format!("{typed} has more than the 1 decimal place {code} allows"),
                    _ => format!("{typed} has more than the {units} decimal places {code} allows"),
                },
            }])));
        }
    }

    let mut supplier_seen = HashMap::new();
    let mut supplier_checks = Checks::default();
    if let Err(err) = check_supplier(
        service,
        tx,
        scope,
        company,
        input.supplier_id,
        None,
        &mut supplier_seen,
    )
    .await?
    {
        supplier_checks.take(Err::<(), _>(err));
    }
    for (idx, c) in valid_charges.iter().enumerate() {
        if let Err(err) = check_supplier(
            service,
            tx,
            scope,
            company,
            c.supplier_id,
            Some(idx + 1),
            &mut supplier_seen,
        )
        .await?
        {
            supplier_checks.take(Err::<(), _>(err));
        }
    }
    refuse!(supplier_checks.finish());

    let mut receipt_ids: Vec<i64> = input.receipt_ids.clone();
    receipt_ids.sort_unstable();
    receipt_ids.dedup();
    let supplier_id = input.supplier_id;
    let scope_copy = scope.clone();

    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_receiving_landed_costs AS lc\
                             (tenant_id,company_id,kind,effective_on,currency_code,supplier_id,reference,notes,created_by_user_id,created_by_impersonator_id,inserted_at,updated_at) \
                             VALUES($1,$2,'allocation',COALESCE($3::text::date,(now() AT TIME ZONE 'UTC')::date),$4,$5,$6,$7,$8,$9,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') \
                             RETURNING {HEADER}"
                        ),
                        &[
                            &scope_copy.tenant(),
                            &company,
                            &effective_on,
                            &currency_code,
                            &supplier_id,
                            &reference,
                            &notes,
                            &scope_copy.user(),
                            &scope_copy.impersonator().map(|i| i.user()),
                        ],
                    )
                    .await?;
                let lc = header_row(&row)?;
                let mut changes = vec![change("landed_cost", lc.id, json!({}), header_json(&lc))];
                for rid in &receipt_ids {
                    changes.push(
                        insert_receipt_link(sql, scope_copy.tenant(), company, lc.id, *rid).await?,
                    );
                }
                for (idx, c) in valid_charges.iter().enumerate() {
                    let line_no = i32::try_from(idx + 1).map_err(|_| Error::Invalid)?;
                    let method = c.allocation_method.as_str();
                    let crow = sql
                        .query_one(
                            &format!(
                                "INSERT INTO supply_chain_receiving_landed_cost_charges AS c\
                                 (tenant_id,company_id,landed_cost_id,line_number,description,charge_type,supplier_id,reference,currency_code,amount,allocation_method) \
                                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING {CHARGE}"
                            ),
                            &[
                                &scope_copy.tenant(),
                                &company,
                                &lc.id,
                                &line_no,
                                &c.description,
                                &c.charge_type,
                                &c.supplier_id,
                                &c.reference,
                                &c.currency_code,
                                &c.amount,
                                &method,
                            ],
                        )
                        .await?;
                    let saved_charge = charge_row(&crow)?;
                    changes.push(change(
                        "landed_cost_charge",
                        saved_charge.id,
                        json!({}),
                        charge_json(lc.id, &saved_charge),
                    ));
                }
                changes.push(insert_event(sql, &scope_copy, company, &lc, None, None).await?);
                Ok((lc.id, changes))
            })
        })
        .await?;
    get(tx.sql(), scope.tenant(), company, id)
        .await?
        .map(Outcome::Saved)
        .ok_or(Error::Internal)
}

async fn locked(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Option<LandedCost>> {
    tx.sql()
        .query_opt(
            "SELECT id FROM supply_chain_receiving_landed_costs WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE",
            &[&scope.tenant(), &company, &id],
        )
        .await?;
    get(tx.sql(), scope.tenant(), company, id).await
}

pub(crate) async fn post(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Outcome<LandedCost>> {
    let current = refuse!(locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::LandedCostNotFound));
    if current.status != LandedCostStatus::Draft {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "posted",
        }));
    }
    let receipts =
        refuse!(validate_receipts(tx.sql(), scope.tenant(), company, &current.receipt_ids).await?);
    let eligible = allocate::eligible_lines(&receipts);
    let computed = refuse!(
        allocate::compute_all(
            tx.sql(),
            &service.currencies,
            scope,
            &current.currency_code,
            &current.effective_on,
            &current.charges,
            &eligible,
        )
        .await?
    );

    let scope_copy = scope.clone();
    let before = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            for cc in &computed {
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_receiving_landed_cost_charges AS c \
                             SET exchange_rate=$4,rate_date=$5::text::date,rate_path=$6,allocated_amount=$7 \
                             WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.id=$3 RETURNING {CHARGE}"
                        ),
                        &[
                            &scope_copy.tenant(),
                            &company,
                            &cc.charge_id,
                            &cc.exchange_rate,
                            &cc.rate_date,
                            &cc.rate_path,
                            &cc.allocated_amount,
                        ],
                    )
                    .await?;
                let updated_charge = charge_row(&row)?;
                let prior_charge = before
                    .charges
                    .iter()
                    .find(|c| c.id == updated_charge.id)
                    .ok_or(Error::Internal)?;
                changes.push(change(
                    "landed_cost_charge",
                    updated_charge.id,
                    charge_json(before.id, prior_charge),
                    charge_json(before.id, &updated_charge),
                ));
                for line in &cc.lines {
                    changes.push(
                        insert_allocation(
                            sql,
                            scope_copy.tenant(),
                            company,
                            before.id,
                            cc.charge_id,
                            line.receipt_id,
                            line.receipt_line_id,
                            line.order_id,
                            line.order_line_id,
                            line.basis_value,
                            line.allocated_amount,
                            line.unit_cost_delta,
                        )
                        .await?,
                    );
                }
            }
            let hrow = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_receiving_landed_costs AS lc \
                         SET status='posted',posted_by_user_id=$4,posted_by_impersonator_id=$5,posted_at=clock_timestamp() AT TIME ZONE 'UTC',updated_at=now() AT TIME ZONE 'UTC' \
                         WHERE lc.tenant_id=$1 AND lc.company_id=$2 AND lc.id=$3 RETURNING {HEADER}"
                    ),
                    &[
                        &scope_copy.tenant(),
                        &company,
                        &before.id,
                        &scope_copy.user(),
                        &scope_copy.impersonator().map(|i| i.user()),
                    ],
                )
                .await?;
            let posted = header_row(&hrow)?;
            changes.push(change(
                "landed_cost",
                posted.id,
                header_json(&before),
                header_json(&posted),
            ));
            changes.push(
                insert_event(
                    sql,
                    &scope_copy,
                    company,
                    &posted,
                    Some(LandedCostStatus::Draft),
                    None,
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;

    let posted = get(tx.sql(), scope.tenant(), company, id)
        .await?
        .ok_or(Error::Internal)?;
    publish(service, tx, company, &posted, &receipts).await?;
    Ok(Outcome::Saved(posted))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    reason_text: &str,
) -> Result<Outcome<LandedCost>> {
    let current = refuse!(locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::LandedCostNotFound));
    if current.status != LandedCostStatus::Draft {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "cancelled",
        }));
    }
    let reason = refuse!(
        validate::text("reason", reason_text, 500, true).map_err(|e| Refusal::Invalid(vec![e]))
    );
    let scope_copy = scope.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_receiving_landed_costs AS lc \
                         SET status='cancelled',cancelled_at=clock_timestamp() AT TIME ZONE 'UTC',updated_at=now() AT TIME ZONE 'UTC' \
                         WHERE lc.tenant_id=$1 AND lc.company_id=$2 AND lc.id=$3 RETURNING {HEADER}"
                    ),
                    &[&scope_copy.tenant(), &company, &current.id],
                )
                .await?;
            let cancelled = header_row(&row)?;
            let changes = vec![
                change(
                    "landed_cost",
                    cancelled.id,
                    header_json(&current),
                    header_json(&cancelled),
                ),
                insert_event(
                    sql,
                    &scope_copy,
                    company,
                    &cancelled,
                    Some(LandedCostStatus::Draft),
                    reason.as_deref(),
                )
                .await?,
            ];
            Ok(((), changes))
        })
    })
    .await?;
    get(tx.sql(), scope.tenant(), company, id)
        .await?
        .map(Outcome::Saved)
        .ok_or(Error::Internal)
}

pub(crate) async fn reverse(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &LandedCostReversal,
) -> Result<Outcome<LandedCost>> {
    let original = refuse!(locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::LandedCostNotFound));
    if original.status != LandedCostStatus::Posted {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: original.status.as_str(),
            target: "reversed",
        }));
    }
    if original.kind == LandedCostKind::Reversal {
        return Ok(Outcome::Refused(Refusal::LandedCostReversalNotReversible));
    }
    if original.reversed_by_landed_cost_id.is_some() {
        return Ok(Outcome::Refused(Refusal::LandedCostAlreadyReversed));
    }
    let mut checks = Checks::default();
    let reason = checks.take(validate::text("reason", &input.reason, 500, true));
    let effective_on = input
        .effective_on
        .as_deref()
        .map(|d| checks.take(validate::date("effective_on", d)));
    let notes = checks.take(validate::text("notes", &input.notes, 1000, false));
    refuse!(checks.finish());

    let mut receipts = Vec::new();
    for &rid in &original.receipt_ids {
        if let Some(r) = crate::records::get(tx.sql(), scope.tenant(), company, rid, false).await? {
            receipts.push(r);
        }
    }

    let orig = original.clone();
    let scope_copy = scope.clone();
    let rev_id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let hrow = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_receiving_landed_costs AS lc\
                             (tenant_id,company_id,kind,reverses_landed_cost_id,reason,effective_on,currency_code,supplier_id,reference,notes,created_by_user_id,created_by_impersonator_id,inserted_at,updated_at) \
                             VALUES($1,$2,'reversal',$3,$4,COALESCE($5::text::date,(now() AT TIME ZONE 'UTC')::date),$6,$7,$8,$9,$10,$11,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') \
                             RETURNING {HEADER}"
                        ),
                        &[
                            &scope_copy.tenant(),
                            &company,
                            &orig.id,
                            &reason,
                            &effective_on,
                            &orig.currency_code,
                            &orig.supplier_id,
                            &orig.reference,
                            &notes,
                            &scope_copy.user(),
                            &scope_copy.impersonator().map(|i| i.user()),
                        ],
                    )
                    .await?;
                let draft = header_row(&hrow)?;
                let mut changes = vec![change("landed_cost", draft.id, json!({}), header_json(&draft))];
                for rid in &orig.receipt_ids {
                    changes.push(
                        insert_receipt_link(sql, scope_copy.tenant(), company, draft.id, *rid)
                            .await?,
                    );
                }
                let mut charge_map = HashMap::new();
                for c in &orig.charges {
                    let method = c.allocation_method.as_str();
                    let crow = sql
                        .query_one(
                            &format!(
                                "INSERT INTO supply_chain_receiving_landed_cost_charges AS c\
                                 (tenant_id,company_id,landed_cost_id,line_number,description,charge_type,supplier_id,reference,currency_code,amount,allocation_method,exchange_rate,rate_date,rate_path,allocated_amount) \
                                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13::text::date,$14,$15) RETURNING {CHARGE}"
                            ),
                            &[
                                &scope_copy.tenant(),
                                &company,
                                &draft.id,
                                &c.line_number,
                                &c.description,
                                &c.charge_type,
                                &c.supplier_id,
                                &c.reference,
                                &c.currency_code,
                                &c.amount,
                                &method,
                                &c.exchange_rate,
                                &c.rate_date,
                                &c.rate_path,
                                &c.allocated_amount,
                            ],
                        )
                        .await?;
                    let saved_charge = charge_row(&crow)?;
                    charge_map.insert(c.id, saved_charge.id);
                    changes.push(change(
                        "landed_cost_charge",
                        saved_charge.id,
                        json!({}),
                        charge_json(draft.id, &saved_charge),
                    ));
                }
                for a in &orig.allocations {
                    let new_cid = *charge_map.get(&a.charge_id).ok_or(Error::Internal)?;
                    changes.push(
                        insert_allocation(
                            sql,
                            scope_copy.tenant(),
                            company,
                            draft.id,
                            new_cid,
                            a.receipt_id,
                            a.receipt_line_id,
                            a.order_id,
                            a.order_line_id,
                            a.basis_value,
                            a.allocated_amount,
                            a.unit_cost_delta,
                        )
                        .await?,
                    );
                }
                changes.push(
                    insert_event(sql, &scope_copy, company, &draft, None, reason.as_deref()).await?,
                );
                let prow = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_receiving_landed_costs AS lc \
                             SET status='posted',posted_by_user_id=$4,posted_by_impersonator_id=$5,posted_at=clock_timestamp() AT TIME ZONE 'UTC',updated_at=now() AT TIME ZONE 'UTC' \
                             WHERE lc.tenant_id=$1 AND lc.company_id=$2 AND lc.id=$3 RETURNING {HEADER}"
                        ),
                        &[
                            &scope_copy.tenant(),
                            &company,
                            &draft.id,
                            &scope_copy.user(),
                            &scope_copy.impersonator().map(|i| i.user()),
                        ],
                    )
                    .await?;
                let posted = header_row(&prow)?;
                changes.push(change(
                    "landed_cost",
                    posted.id,
                    header_json(&draft),
                    header_json(&posted),
                ));
                changes.push(
                    insert_event(
                        sql,
                        &scope_copy,
                        company,
                        &posted,
                        Some(LandedCostStatus::Draft),
                        reason.as_deref(),
                    )
                    .await?,
                );
                Ok((posted.id, changes))
            })
        })
        .await?;

    let posted = get(tx.sql(), scope.tenant(), company, rev_id)
        .await?
        .ok_or(Error::Internal)?;
    publish(service, tx, company, &posted, &receipts).await?;
    Ok(Outcome::Saved(posted))
}

async fn publish(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    company: i64,
    lc: &LandedCost,
    receipts: &[crate::Receipt],
) -> Result<()> {
    let posting = lc
        .events
        .iter()
        .rfind(|e| e.to_status == LandedCostStatus::Posted)
        .ok_or(Error::Internal)?;
    let row = tx
        .sql()
        .query_one(
            "SELECT to_char(occurred_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM supply_chain_receiving_landed_cost_events \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tx.context().tenant, &company, &posting.id],
        )
        .await?;
    let posted_at: String = row.try_get(0)?;
    let name = match lc.kind {
        LandedCostKind::Allocation => LANDED_COST_POSTED,
        LandedCostKind::Reversal => LANDED_COST_REVERSED,
    };

    let receipt_map: HashMap<i64, &crate::Receipt> = receipts.iter().map(|r| (r.id, r)).collect();
    let charge_map: HashMap<i64, &LandedCostCharge> =
        lc.charges.iter().map(|c| (c.id, c)).collect();

    // Group allocations by (receipt_id, receipt_line_id) so we emit one bounded
    // durable event per receipt line on subject `order:<order_id>`.
    let mut by_line: BTreeMap<(i64, i64), Vec<&LandedCostAllocation>> = BTreeMap::new();
    for a in &lc.allocations {
        by_line
            .entry((a.receipt_id, a.receipt_line_id))
            .or_default()
            .push(a);
    }

    let part_count = by_line.len();
    for (idx, ((receipt_id, receipt_line_id), allocs)) in by_line.into_iter().enumerate() {
        let first = allocs[0];
        let receipt = receipt_map.get(&receipt_id);
        let rline = receipt.and_then(|r| r.lines.iter().find(|l| l.id == receipt_line_id));
        let total_allocated: Decimal = allocs
            .iter()
            .map(|a| a.allocated_amount)
            .fold(Decimal::ZERO, |a, b| a.saturating_add(b));
        let total_delta: Decimal = allocs
            .iter()
            .map(|a| a.unit_cost_delta)
            .fold(Decimal::ZERO, |a, b| a.saturating_add(b));
        let breakdown: Vec<Value> = allocs
            .iter()
            .filter_map(|a| {
                let c = charge_map.get(&a.charge_id)?;
                Some(json!({
                    "charge_id": c.id,
                    "description": c.description,
                    "charge_type": c.charge_type,
                    "allocation_method": c.allocation_method.as_str(),
                    "source_currency": c.currency_code,
                    "source_amount": c.amount.to_string(),
                    "exchange_rate": c.exchange_rate.map(|r| r.to_string()),
                    "allocated_amount": a.allocated_amount.to_string(),
                    "unit_cost_delta": a.unit_cost_delta.to_string(),
                }))
            })
            .collect();

        let payload = json!({
            "company_id": company,
            "posting_id": posting.id,
            "posted_at": posted_at,
            "landed_cost_id": lc.id,
            "landed_cost_number": lc.landed_cost_number,
            "kind": lc.kind.as_str(),
            "reverses_landed_cost_id": lc.reverses_landed_cost_id,
            "reason": lc.reason,
            "effective_on": lc.effective_on,
            "currency_code": lc.currency_code,
            "supplier_id": lc.supplier_id,
            "reference": lc.reference,
            "receipt_id": receipt_id,
            "receipt_number": receipt.map(|r| r.receipt_number),
            "order_id": first.order_id,
            "order_number": receipt.map(|r| r.order_number),
            "order_line_id": first.order_line_id,
            "receipt_line_id": receipt_line_id,
            "received_quantity": rline.map(|l| l.received_quantity.to_string()),
            "allocated_amount": total_allocated.to_string(),
            "unit_cost_delta": total_delta.to_string(),
            "charges": breakdown,
            "part_index": idx + 1,
            "part_count": part_count,
        });
        let subject = format!("order:{}", first.order_id);
        let key = format!(
            "landed_cost_posting:{}:receipt_line:{}",
            posting.id, receipt_line_id
        );
        service
            .events
            .record(
                tx,
                NewEvent {
                    name,
                    subject: &subject,
                    key: &key,
                    payload,
                },
            )
            .await?;
    }
    Ok(())
}
