//! Landed cost currency conversion and proportional line allocation.
//!
//! Each charge is converted to the landed cost's currency via Core Currency on
//! `effective_on`, then allocated across eligible posted receipt lines
//! (`received_quantity > 0`) by value, quantity or weight. Rounding uses the
//! target currency's minor units (half away from zero) with any remainder
//! assigned to the largest-basis line (tie-broken by lowest `receipt_line_id`)
//! so the allocated amounts sum to the converted charge amount with zero drift.
use super::types::{AllocationMethod, LandedCostCharge};
use crate::{Receipt, Refusal};
use bilibi_currency::{Currencies, Request as ConvertRequest};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use tokio_postgres::Transaction;

pub(crate) struct EligibleLine {
    pub receipt_id: i64,
    pub receipt_currency: Option<String>,
    pub order_id: i64,
    pub receipt_line_id: i64,
    pub order_line_id: i64,
    pub received_quantity: Decimal,
    pub unit_price: Decimal,
    pub unit_weight: Option<Decimal>,
}

pub(crate) struct ComputedCharge {
    pub charge_id: i64,
    pub exchange_rate: Decimal,
    pub rate_date: String,
    pub rate_path: String,
    pub allocated_amount: Decimal,
    pub lines: Vec<ComputedLineAllocation>,
}

pub(crate) struct ComputedLineAllocation {
    pub receipt_id: i64,
    pub receipt_line_id: i64,
    pub order_id: i64,
    pub order_line_id: i64,
    pub basis_value: Decimal,
    pub allocated_amount: Decimal,
    pub unit_cost_delta: Decimal,
}

fn parse_date(iso: &str) -> Result<Date> {
    iso.parse::<Date>().map_err(|_| Error::Invalid)
}

async fn convert_amount(
    sql: &Transaction<'_>,
    currencies: &Currencies,
    scope: &Scope,
    amount: Decimal,
    from: &str,
    to: &str,
    on: Date,
    on_str: &str,
) -> Result<std::result::Result<bilibi_currency::Conversion, Refusal>> {
    match currencies
        .convert(sql, scope, &ConvertRequest::new(amount, from, to, on))
        .await?
    {
        Ok(conv) => Ok(Ok(conv)),
        Err(bilibi_currency::Refusal::NoRate { .. } | bilibi_currency::Refusal::NoBase) => {
            Ok(Err(Refusal::NoExchangeRate {
                from: from.to_owned(),
                to: to.to_owned(),
                on: on_str.to_owned(),
            }))
        }
        Err(other) => Ok(Err(Refusal::Invalid(vec![crate::FieldError::new(
            "currency_code",
            other.message(),
        )]))),
    }
}

pub(crate) fn eligible_lines(receipts: &[Receipt]) -> Vec<EligibleLine> {
    let mut out = Vec::new();
    for r in receipts {
        for l in &r.lines {
            if l.received_quantity > Decimal::ZERO {
                out.push(EligibleLine {
                    receipt_id: r.id,
                    receipt_currency: r.currency_code.clone(),
                    order_id: r.order_id,
                    receipt_line_id: l.id,
                    order_line_id: l.order_line_id,
                    received_quantity: l.received_quantity,
                    unit_price: l.unit_price,
                    unit_weight: l.unit_weight,
                });
            }
        }
    }
    out.sort_by_key(|l| (l.receipt_id, l.receipt_line_id));
    out
}

pub(crate) async fn compute_all(
    sql: &Transaction<'_>,
    currencies: &Currencies,
    scope: &Scope,
    target_currency: &str,
    effective_on: &str,
    charges: &[LandedCostCharge],
    lines: &[EligibleLine],
) -> Result<std::result::Result<Vec<ComputedCharge>, Refusal>> {
    if lines.is_empty() {
        return Ok(Err(Refusal::ZeroAllocationBasis("received quantity")));
    }
    let on = parse_date(effective_on)?;
    let minor_units = currencies
        .get(sql, scope, target_currency)
        .await?
        .map_or(2u32, |c| c.minor_units);

    let mut results = Vec::with_capacity(charges.len());
    for charge in charges {
        let conv = match convert_amount(
            sql,
            currencies,
            scope,
            charge.amount,
            &charge.currency_code,
            target_currency,
            on,
            effective_on,
        )
        .await?
        {
            Ok(c) => c,
            Err(refusal) => return Ok(Err(refusal)),
        };

        let mut bases: Vec<(&EligibleLine, Decimal)> = Vec::with_capacity(lines.len());
        let mut total_basis = Decimal::ZERO;
        for line in lines {
            let basis = match charge.allocation_method {
                AllocationMethod::Quantity => line.received_quantity,
                AllocationMethod::Weight => {
                    let w = line.unit_weight.unwrap_or(Decimal::ZERO);
                    line.received_quantity * w
                }
                AllocationMethod::Value => {
                    let raw = line.received_quantity * line.unit_price;
                    if raw == Decimal::ZERO {
                        Decimal::ZERO
                    } else if let Some(rc) = &line.receipt_currency {
                        if rc != target_currency {
                            match convert_amount(
                                sql,
                                currencies,
                                scope,
                                raw,
                                rc,
                                target_currency,
                                on,
                                effective_on,
                            )
                            .await?
                            {
                                Ok(c) => c.amount,
                                Err(refusal) => return Ok(Err(refusal)),
                            }
                        } else {
                            raw
                        }
                    } else {
                        raw
                    }
                }
            };
            if basis > Decimal::ZERO {
                total_basis += basis;
                bases.push((line, basis));
            }
        }
        if total_basis <= Decimal::ZERO || bases.is_empty() {
            return Ok(Err(Refusal::ZeroAllocationBasis(
                charge.allocation_method.as_str(),
            )));
        }

        let total_to_allocate = conv.amount;
        let mut allocated: Vec<ComputedLineAllocation> = Vec::with_capacity(bases.len());
        let mut sum_allocated = Decimal::ZERO;
        let mut remainder_idx = 0usize;
        let mut max_basis = Decimal::ZERO;

        for (idx, (line, basis)) in bases.iter().enumerate() {
            if *basis > max_basis {
                max_basis = *basis;
                remainder_idx = idx;
            }
            let share = (total_to_allocate * *basis / total_basis)
                .round_dp_with_strategy(minor_units, RoundingStrategy::MidpointAwayFromZero);
            sum_allocated += share;
            allocated.push(ComputedLineAllocation {
                receipt_id: line.receipt_id,
                receipt_line_id: line.receipt_line_id,
                order_id: line.order_id,
                order_line_id: line.order_line_id,
                basis_value: basis.round_dp(6),
                allocated_amount: share,
                unit_cost_delta: Decimal::ZERO,
            });
        }
        let remainder = total_to_allocate - sum_allocated;
        if remainder != Decimal::ZERO {
            allocated[remainder_idx].allocated_amount += remainder;
        }
        for (item, (line, _)) in allocated.iter_mut().zip(bases.iter()) {
            item.unit_cost_delta = (item.allocated_amount / line.received_quantity)
                .round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero);
        }

        results.push(ComputedCharge {
            charge_id: charge.id,
            exchange_rate: conv.quote.rate,
            rate_date: conv.quote.rate_date.to_string(),
            rate_path: conv.quote.path.as_str().to_owned(),
            allocated_amount: total_to_allocate,
            lines: allocated,
        });
    }
    Ok(Ok(results))
}
