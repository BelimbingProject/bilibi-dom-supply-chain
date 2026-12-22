//! SQL reads, row mapping and audit JSON for landed cost records.
use super::types::*;
use crate::records::change;
use bilibi_database::{Change, Error, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row, Transaction};

pub(crate) const HEADER: &str = "lc.id,lc.landed_cost_number,lc.kind,lc.status,lc.reverses_landed_cost_id,lc.reason,to_char(lc.effective_on,'YYYY-MM-DD'),lc.currency_code,lc.supplier_id,lc.reference,lc.notes,lc.created_by_user_id,lc.created_by_impersonator_id,lc.posted_by_user_id,lc.posted_by_impersonator_id,lc.posted_at,lc.cancelled_at,lc.inserted_at,lc.updated_at";
pub(crate) const CHARGE: &str = "c.id,c.line_number,c.description,c.charge_type,c.supplier_id,c.reference,c.currency_code,c.amount,c.allocation_method,c.exchange_rate,to_char(c.rate_date,'YYYY-MM-DD'),c.rate_path,c.allocated_amount";
const ALLOC: &str = "a.id,a.charge_id,a.receipt_id,a.receipt_line_id,a.order_id,a.order_line_id,a.basis_value,a.allocated_amount,a.unit_cost_delta";

fn parse_status(v: &str) -> Result<LandedCostStatus> {
    LandedCostStatus::parse(v).ok_or(Error::Internal)
}

fn parse_kind(v: &str) -> Result<LandedCostKind> {
    match v {
        "allocation" => Ok(LandedCostKind::Allocation),
        "reversal" => Ok(LandedCostKind::Reversal),
        _ => Err(Error::Internal),
    }
}

pub(crate) fn header_row(row: &Row) -> Result<LandedCost> {
    Ok(LandedCost {
        id: row.try_get(0)?,
        landed_cost_number: row.try_get(1)?,
        kind: parse_kind(row.try_get(2)?)?,
        status: parse_status(row.try_get(3)?)?,
        reverses_landed_cost_id: row.try_get(4)?,
        reason: row.try_get(5)?,
        effective_on: row.try_get(6)?,
        currency_code: row.try_get(7)?,
        minor_units: 2,
        supplier_id: row.try_get(8)?,
        reference: row.try_get(9)?,
        notes: row.try_get(10)?,
        created_by_user_id: row.try_get(11)?,
        created_by_impersonator_id: row.try_get(12)?,
        posted_by_user_id: row.try_get(13)?,
        posted_by_impersonator_id: row.try_get(14)?,
        posted_at: row.try_get(15)?,
        cancelled_at: row.try_get(16)?,
        inserted_at: row.try_get(17)?,
        updated_at: row.try_get(18)?,
        reverses_landed_cost_number: None,
        reversed_by_landed_cost_id: None,
        reversed_by_landed_cost_number: None,
        receipt_ids: Vec::new(),
        charges: Vec::new(),
        allocations: Vec::new(),
        events: Vec::new(),
    })
}

pub(crate) fn charge_row(row: &Row) -> Result<LandedCostCharge> {
    let method: &str = row.try_get(8)?;
    Ok(LandedCostCharge {
        id: row.try_get(0)?,
        line_number: row.try_get(1)?,
        description: row.try_get(2)?,
        charge_type: row.try_get(3)?,
        supplier_id: row.try_get(4)?,
        reference: row.try_get(5)?,
        currency_code: row.try_get(6)?,
        minor_units: 2,
        amount: row.try_get(7)?,
        allocation_method: AllocationMethod::parse(method).ok_or(Error::Internal)?,
        exchange_rate: row.try_get(9)?,
        rate_date: row.try_get(10)?,
        rate_path: row.try_get(11)?,
        allocated_amount: row.try_get(12)?,
    })
}

fn alloc_row(row: &Row) -> Result<LandedCostAllocation> {
    Ok(LandedCostAllocation {
        id: row.try_get(0)?,
        charge_id: row.try_get(1)?,
        receipt_id: row.try_get(2)?,
        receipt_line_id: row.try_get(3)?,
        order_id: row.try_get(4)?,
        order_line_id: row.try_get(5)?,
        basis_value: row.try_get(6)?,
        allocated_amount: row.try_get(7)?,
        unit_cost_delta: row.try_get(8)?,
    })
}

fn event_row(row: &Row) -> Result<LandedCostEvent> {
    Ok(LandedCostEvent {
        id: row.try_get(0)?,
        from_status: row
            .try_get::<_, Option<&str>>(1)?
            .map(parse_status)
            .transpose()?,
        to_status: parse_status(row.try_get(2)?)?,
        actor_user_id: row.try_get(3)?,
        actor_impersonator_id: row.try_get(4)?,
        reason: row.try_get(5)?,
        occurred_at: row.try_get(6)?,
    })
}

pub(crate) fn header_json(lc: &LandedCost) -> Value {
    json!({
        "id": lc.id,
        "landed_cost_number": lc.landed_cost_number,
        "kind": lc.kind.as_str(),
        "status": lc.status.as_str(),
        "reverses_landed_cost_id": lc.reverses_landed_cost_id,
        "reason": lc.reason,
        "effective_on": lc.effective_on,
        "currency_code": lc.currency_code,
        "supplier_id": lc.supplier_id,
        "reference": lc.reference,
        "notes": lc.notes,
        "created_by_user_id": lc.created_by_user_id,
        "posted_by_user_id": lc.posted_by_user_id,
    })
}

pub(crate) fn charge_json(lc_id: i64, c: &LandedCostCharge) -> Value {
    json!({
        "id": c.id,
        "landed_cost_id": lc_id,
        "line_number": c.line_number,
        "description": c.description,
        "charge_type": c.charge_type,
        "supplier_id": c.supplier_id,
        "reference": c.reference,
        "currency_code": c.currency_code,
        "amount": c.amount.to_string(),
        "allocation_method": c.allocation_method.as_str(),
        "exchange_rate": c.exchange_rate.map(|r| r.to_string()),
        "rate_date": c.rate_date,
        "rate_path": c.rate_path,
        "allocated_amount": c.allocated_amount.map(|a| a.to_string()),
    })
}

async fn load(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    rows: &[Row],
    detail: bool,
) -> Result<Vec<LandedCost>> {
    let mut items = rows.iter().map(header_row).collect::<Result<Vec<_>>>()?;
    let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
    if ids.is_empty() {
        return Ok(items);
    }
    let pos: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();

    let receipts = c
        .query(
            "SELECT landed_cost_id,receipt_id FROM supply_chain_receiving_landed_cost_receipts \
             WHERE tenant_id=$1 AND company_id=$2 AND landed_cost_id=ANY($3) ORDER BY receipt_id",
            &[&tenant, &company, &ids],
        )
        .await?;
    for row in &receipts {
        let lc_id: i64 = row.try_get(0)?;
        if let Some(&i) = pos.get(&lc_id) {
            items[i].receipt_ids.push(row.try_get(1)?);
        }
    }

    let charges = c
        .query(
            &format!(
                "SELECT {CHARGE},c.landed_cost_id FROM supply_chain_receiving_landed_cost_charges c \
                 WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.landed_cost_id=ANY($3) ORDER BY c.line_number"
            ),
            &[&tenant, &company, &ids],
        )
        .await?;
    for row in &charges {
        let lc_id: i64 = row.try_get(13)?;
        if let Some(&i) = pos.get(&lc_id) {
            items[i].charges.push(charge_row(row)?);
        }
    }

    let links = c
        .query(
            "SELECT lc.id,o.landed_cost_number,v.id,v.landed_cost_number \
             FROM supply_chain_receiving_landed_costs lc \
             LEFT JOIN supply_chain_receiving_landed_costs o ON o.tenant_id=lc.tenant_id AND o.company_id=lc.company_id AND o.id=lc.reverses_landed_cost_id \
             LEFT JOIN supply_chain_receiving_landed_costs v ON v.tenant_id=lc.tenant_id AND v.company_id=lc.company_id AND v.reverses_landed_cost_id=lc.id AND v.status='posted' \
             WHERE lc.tenant_id=$1 AND lc.company_id=$2 AND lc.id=ANY($3)",
            &[&tenant, &company, &ids],
        )
        .await?;
    for row in &links {
        let id: i64 = row.try_get(0)?;
        if let Some(&i) = pos.get(&id) {
            items[i].reverses_landed_cost_number = row.try_get(1)?;
            items[i].reversed_by_landed_cost_id = row.try_get(2)?;
            items[i].reversed_by_landed_cost_number = row.try_get(3)?;
        }
    }

    if detail {
        let allocs = c
            .query(
                &format!(
                    "SELECT {ALLOC},a.landed_cost_id FROM supply_chain_receiving_landed_cost_allocations a \
                     WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.landed_cost_id=ANY($3) ORDER BY a.id"
                ),
                &[&tenant, &company, &ids],
            )
            .await?;
        for row in &allocs {
            let lc_id: i64 = row.try_get(9)?;
            if let Some(&i) = pos.get(&lc_id) {
                items[i].allocations.push(alloc_row(row)?);
            }
        }

        let events = c
            .query(
                "SELECT id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at,landed_cost_id \
                 FROM supply_chain_receiving_landed_cost_events \
                 WHERE tenant_id=$1 AND company_id=$2 AND landed_cost_id=ANY($3) ORDER BY id",
                &[&tenant, &company, &ids],
            )
            .await?;
        for row in &events {
            let lc_id: i64 = row.try_get(7)?;
            if let Some(&i) = pos.get(&lc_id) {
                items[i].events.push(event_row(row)?);
            }
        }
    }
    Ok(items)
}

pub(crate) async fn get(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Option<LandedCost>> {
    let rows = c
        .query(
            &format!(
                "SELECT {HEADER} FROM supply_chain_receiving_landed_costs lc \
                 WHERE lc.tenant_id=$1 AND lc.company_id=$2 AND lc.id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?;
    Ok(load(c, tenant, company, &rows, true).await?.pop())
}

pub(crate) async fn list(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    query: LandedCostQuery,
) -> Result<Vec<LandedCost>> {
    if !(1..=500).contains(&query.limit) {
        return Err(Error::Invalid);
    }
    let status = query.status.map(LandedCostStatus::as_str);
    let rows = c
        .query(
            &format!(
                "SELECT {HEADER} FROM supply_chain_receiving_landed_costs lc \
                 WHERE lc.tenant_id=$1 AND lc.company_id=$2 \
                   AND ($3::text IS NULL OR lc.status=$3) \
                   AND ($4::bigint IS NULL OR EXISTS ( \
                       SELECT 1 FROM supply_chain_receiving_landed_cost_receipts r \
                       WHERE r.landed_cost_id=lc.id AND r.receipt_id=$4 \
                   )) \
                 ORDER BY lc.landed_cost_number DESC LIMIT $5"
            ),
            &[&tenant, &company, &status, &query.receipt_id, &query.limit],
        )
        .await?;
    load(c, tenant, company, &rows, false).await
}

pub(crate) async fn has_active_for_receipt(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    receipt_id: i64,
) -> Result<bool> {
    let row = c
        .query_opt(
            "SELECT 1 FROM supply_chain_receiving_landed_costs lc \
             JOIN supply_chain_receiving_landed_cost_receipts r ON r.landed_cost_id=lc.id \
             WHERE lc.tenant_id=$1 AND lc.company_id=$2 AND r.receipt_id=$3 \
               AND lc.kind='allocation' AND lc.status='posted' \
               AND NOT EXISTS ( \
                 SELECT 1 FROM supply_chain_receiving_landed_costs rev \
                 WHERE rev.tenant_id=lc.tenant_id AND rev.company_id=lc.company_id \
                   AND rev.reverses_landed_cost_id=lc.id AND rev.status='posted' \
               ) LIMIT 1",
            &[&tenant, &company, &receipt_id],
        )
        .await?;
    Ok(row.is_some())
}

pub(crate) async fn receipt_line_summaries(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    receipt_id: i64,
) -> Result<Vec<ReceiptLineLandedSummary>> {
    let rows = c
        .query(
            "SELECT a.receipt_line_id, lc.currency_code, \
                    SUM(CASE WHEN lc.kind='allocation' THEN a.allocated_amount ELSE -a.allocated_amount END) AS net_amount, \
                    SUM(CASE WHEN lc.kind='allocation' THEN a.unit_cost_delta ELSE -a.unit_cost_delta END) AS net_delta \
             FROM supply_chain_receiving_landed_cost_allocations a \
             JOIN supply_chain_receiving_landed_costs lc ON lc.id=a.landed_cost_id \
             WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.receipt_id=$3 AND lc.status='posted' \
             GROUP BY a.receipt_line_id, lc.currency_code \
             HAVING SUM(CASE WHEN lc.kind='allocation' THEN a.allocated_amount ELSE -a.allocated_amount END) <> 0 \
             ORDER BY a.receipt_line_id, lc.currency_code",
            &[&tenant, &company, &receipt_id],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(ReceiptLineLandedSummary {
                receipt_line_id: row.try_get(0)?,
                currency_code: row.try_get(1)?,
                minor_units: 2,
                allocated_amount: row.try_get(2)?,
                unit_cost_delta: row.try_get(3)?,
            })
        })
        .collect()
}

pub(crate) fn allocation_json(
    id: i64,
    lc_id: i64,
    charge_id: i64,
    receipt_line_id: i64,
    allocated_amount: Decimal,
    unit_cost_delta: Decimal,
) -> Value {
    json!({
        "id": id,
        "landed_cost_id": lc_id,
        "charge_id": charge_id,
        "receipt_line_id": receipt_line_id,
        "allocated_amount": allocated_amount.to_string(),
        "unit_cost_delta": unit_cost_delta.to_string(),
    })
}

pub(crate) async fn insert_receipt_link(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    lc_id: i64,
    receipt_id: i64,
) -> Result<Change> {
    let link_id: i64 = sql
        .query_one(
            "INSERT INTO supply_chain_receiving_landed_cost_receipts(tenant_id,company_id,landed_cost_id,receipt_id) VALUES($1,$2,$3,$4) RETURNING id",
            &[&tenant, &company, &lc_id, &receipt_id],
        )
        .await?
        .try_get(0)?;
    Ok(change(
        "landed_cost_receipt",
        link_id,
        json!({}),
        json!({"landed_cost_id": lc_id, "receipt_id": receipt_id}),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_allocation(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    lc_id: i64,
    charge_id: i64,
    receipt_id: i64,
    receipt_line_id: i64,
    order_id: i64,
    order_line_id: i64,
    basis_value: Decimal,
    allocated_amount: Decimal,
    unit_cost_delta: Decimal,
) -> Result<Change> {
    let aid: i64 = sql
        .query_one(
            "INSERT INTO supply_chain_receiving_landed_cost_allocations\
             (tenant_id,company_id,landed_cost_id,charge_id,receipt_id,receipt_line_id,order_id,order_line_id,basis_value,allocated_amount,unit_cost_delta) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id",
            &[
                &tenant,
                &company,
                &lc_id,
                &charge_id,
                &receipt_id,
                &receipt_line_id,
                &order_id,
                &order_line_id,
                &basis_value,
                &allocated_amount,
                &unit_cost_delta,
            ],
        )
        .await?
        .try_get(0)?;
    Ok(change(
        "landed_cost_allocation",
        aid,
        json!({}),
        allocation_json(
            aid,
            lc_id,
            charge_id,
            receipt_line_id,
            allocated_amount,
            unit_cost_delta,
        ),
    ))
}

pub(crate) async fn insert_event(
    sql: &Transaction<'_>,
    scope: &Scope,
    company: i64,
    lc: &LandedCost,
    from: Option<LandedCostStatus>,
    reason: Option<&str>,
) -> Result<Change> {
    let row = sql
        .query_one(
            "INSERT INTO supply_chain_receiving_landed_cost_events(tenant_id,company_id,landed_cost_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at",
            &[
                &scope.tenant(),
                &company,
                &lc.id,
                &from.map(LandedCostStatus::as_str),
                &lc.status.as_str(),
                &scope.user(),
                &scope.impersonator().map(|i| i.user()),
                &reason,
            ],
        )
        .await?;
    let e = event_row(&row)?;
    Ok(change(
        "landed_cost_event",
        e.id,
        json!({}),
        json!({
            "id": e.id,
            "landed_cost_id": lc.id,
            "from_status": e.from_status.map(LandedCostStatus::as_str),
            "to_status": e.to_status.as_str(),
            "actor_user_id": e.actor_user_id,
            "reason": e.reason,
        }),
    ))
}
