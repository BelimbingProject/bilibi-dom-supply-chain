//! Landed cost currency conversion and proportional line allocation.
//!
//! Each charge is converted to the landed cost's currency via Core Currency on
//! `effective_on`, then allocated across eligible posted receipt lines
//! (`received_quantity > 0`) by value, quantity or weight. Rounding uses the
//! largest-remainder (Hamilton) method at the target currency's minor units
//! (tie-broken by largest basis, then lowest `receipt_line_id`) so every
//! allocated amount is nonnegative and sums to the converted charge amount.
use super::types::{AllocationMethod, LandedCostCharge};
use crate::{FieldError, Receipt, Refusal};
use bilibi_currency::{Currencies, Request as ConvertRequest};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::HashMap;
use tokio_postgres::Transaction;

const AMOUNT_LIMIT: Decimal = Decimal::from_parts(1_874_919_424, 2_328_306, 0, false, 0);
const BASIS_LIMIT: Decimal = Decimal::from_parts(1_408_965_024, 232_830_643, 0, false, 0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct U512([u64; 8]);

impl U512 {
    const ZERO: Self = Self([0; 8]);
    const ONE: Self = Self([1, 0, 0, 0, 0, 0, 0, 0]);

    fn from_u128(v: u128) -> Self {
        Self([v as u64, (v >> 64) as u64, 0, 0, 0, 0, 0, 0])
    }

    fn to_u128(self) -> Option<u128> {
        if self.0[2..].iter().any(|&w| w != 0) {
            return None;
        }
        Some(u128::from(self.0[0]) | (u128::from(self.0[1]) << 64))
    }

    fn bit(self, idx: usize) -> bool {
        (self.0[idx / 64] >> (idx % 64)) & 1 == 1
    }

    fn set_bit(&mut self, idx: usize) {
        self.0[idx / 64] |= 1u64 << (idx % 64);
    }

    fn shl1(&mut self) {
        let mut carry = 0u64;
        for w in &mut self.0 {
            let next = *w >> 63;
            *w = (*w << 1) | carry;
            carry = next;
        }
    }

    fn sub_assign(&mut self, rhs: &Self) {
        let mut borrow = 0u128;
        for (a, &b) in self.0.iter_mut().zip(rhs.0.iter()) {
            let lhs = u128::from(*a);
            let sub = u128::from(b) + borrow;
            if lhs >= sub {
                *a = (lhs - sub) as u64;
                borrow = 0;
            } else {
                *a = ((1u128 << 64) + lhs - sub) as u64;
                borrow = 1;
            }
        }
    }

    fn checked_add(self, rhs: Self) -> Option<Self> {
        let mut out = [0u64; 8];
        let mut carry = 0u128;
        for (i, (&a, &b)) in self.0.iter().zip(rhs.0.iter()).enumerate() {
            let sum = u128::from(a) + u128::from(b) + carry;
            out[i] = sum as u64;
            carry = sum >> 64;
        }
        if carry != 0 {
            return None;
        }
        Some(Self(out))
    }

    fn checked_mul(self, rhs: Self) -> Option<Self> {
        let mut out = [0u128; 8];
        for (i, &a) in self.0.iter().enumerate() {
            if a == 0 {
                continue;
            }
            for (j, &b) in rhs.0.iter().enumerate() {
                if b == 0 {
                    continue;
                }
                if i + j >= 8 {
                    return None;
                }
                let prod = u128::from(a) * u128::from(b);
                let sum = out[i + j] + prod;
                out[i + j] = sum & u128::from(u64::MAX);
                let carry = sum >> 64;
                if carry != 0 {
                    let mut k = i + j + 1;
                    let mut c = carry;
                    while c != 0 {
                        if k >= 8 {
                            return None;
                        }
                        let s = out[k] + c;
                        out[k] = s & u128::from(u64::MAX);
                        c = s >> 64;
                        k += 1;
                    }
                }
            }
        }
        Some(Self(out.map(|w| w as u64)))
    }

    fn pow10(exp: u32) -> Option<Self> {
        let ten = Self::from_u128(10);
        let mut acc = Self::ONE;
        for _ in 0..exp {
            acc = acc.checked_mul(ten)?;
        }
        Some(acc)
    }

    fn div_rem(num: Self, den: Self) -> (Self, Self) {
        let mut q = Self::ZERO;
        let mut r = Self::ZERO;
        for i in (0..512).rev() {
            r.shl1();
            if num.bit(i) {
                r.0[0] |= 1;
            }
            if r >= den {
                r.sub_assign(&den);
                q.set_bit(i);
            }
        }
        (q, r)
    }
}

impl Ord for U512 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        for i in (0..8).rev() {
            match self.0[i].cmp(&other.0[i]) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            }
        }
        std::cmp::Ordering::Equal
    }
}

impl PartialOrd for U512 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn overflow_error(line: usize, message: &str) -> Refusal {
    Refusal::Invalid(vec![FieldError {
        field: "amount",
        line: Some(line),
        message: message.into(),
    }])
}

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

/// The decimals of a currency; two when Core does not know it.
pub(crate) async fn currency_units(
    client: &(impl tokio_postgres::GenericClient + Sync),
    currencies: &Currencies,
    scope: &Scope,
    code: &str,
) -> Result<u32> {
    Ok(currencies
        .get(client, scope, code)
        .await?
        .map_or(2, |currency| currency.minor_units))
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
    let minor_units = currency_units(sql, currencies, scope, target_currency).await?;
    if minor_units > 4 {
        return Ok(Err(Refusal::Invalid(vec![FieldError::new(
            "currency_code",
            "has unsupported minor units",
        )])));
    }

    // The value basis is the line amount: rounded to the receipt's currency.
    let mut line_units: HashMap<&str, u32> = HashMap::from([(target_currency, minor_units)]);
    for line in lines {
        let code = line.receipt_currency.as_deref().unwrap_or(target_currency);
        if !line_units.contains_key(code) {
            line_units.insert(code, currency_units(sql, currencies, scope, code).await?);
        }
    }

    let mut results = Vec::with_capacity(charges.len());
    for (charge_idx, charge) in charges.iter().enumerate() {
        let charge_line = charge_idx + 1;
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

        let total_to_allocate = conv
            .amount
            .round_dp_with_strategy(minor_units, RoundingStrategy::MidpointAwayFromZero);
        if total_to_allocate < Decimal::ZERO || total_to_allocate >= AMOUNT_LIMIT {
            return Ok(Err(overflow_error(
                charge_line,
                "makes the allocated amount too large",
            )));
        }

        let mut bases: Vec<(&EligibleLine, Decimal, Decimal)> = Vec::with_capacity(lines.len());
        for line in lines {
            let basis = match charge.allocation_method {
                AllocationMethod::Quantity => line.received_quantity,
                AllocationMethod::Weight => {
                    let w = line.unit_weight.unwrap_or(Decimal::ZERO);
                    let Some(v) = line.received_quantity.checked_mul(w) else {
                        return Ok(Err(overflow_error(
                            charge_line,
                            "produces a weight basis that is too large",
                        )));
                    };
                    v
                }
                AllocationMethod::Value => {
                    let Some(raw) = line.received_quantity.checked_mul(line.unit_price) else {
                        return Ok(Err(overflow_error(
                            charge_line,
                            "produces a value basis that is too large",
                        )));
                    };
                    let code = line.receipt_currency.as_deref().unwrap_or(target_currency);
                    let raw = raw.round_dp_with_strategy(
                        line_units.get(code).copied().unwrap_or(minor_units),
                        RoundingStrategy::MidpointAwayFromZero,
                    );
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
                let basis_value =
                    basis.round_dp_with_strategy(6, RoundingStrategy::MidpointAwayFromZero);
                if basis_value >= BASIS_LIMIT {
                    return Ok(Err(overflow_error(
                        charge_line,
                        "produces an allocation basis that is too large",
                    )));
                }
                if basis_value > Decimal::ZERO {
                    bases.push((line, basis, basis_value));
                }
            }
        }
        if bases.is_empty() {
            return Ok(Err(Refusal::ZeroAllocationBasis(
                charge.allocation_method.as_str(),
            )));
        }

        let norm_total = total_to_allocate.normalize();
        let m_total = u128::try_from(norm_total.mantissa()).map_err(|_| Error::Internal)?;
        let scale_diff = minor_units
            .checked_sub(norm_total.scale())
            .ok_or(Error::Internal)?;
        let total_minor = m_total
            .checked_mul(10u128.pow(scale_diff))
            .ok_or(Error::Internal)?;

        let norm_bases: Vec<Decimal> = bases.iter().map(|(_, b, _)| b.normalize()).collect();
        let max_basis_scale = norm_bases.iter().map(Decimal::scale).max().unwrap_or(0);
        let mut scaled_bases: Vec<U512> = Vec::with_capacity(bases.len());
        let mut den_sum = U512::ZERO;
        for norm_b in &norm_bases {
            let m_b = u128::try_from(norm_b.mantissa()).map_err(|_| Error::Internal)?;
            let scaled_b = U512::from_u128(m_b)
                .checked_mul(U512::pow10(max_basis_scale - norm_b.scale()).ok_or(Error::Internal)?)
                .ok_or(Error::Internal)?;
            den_sum = match den_sum.checked_add(scaled_b) {
                Some(sum) => sum,
                None => {
                    return Ok(Err(overflow_error(
                        charge_line,
                        "produces a total allocation basis that is too large",
                    )));
                }
            };
            scaled_bases.push(scaled_b);
        }

        let mul_num = U512::from_u128(total_minor);
        let mut q_vals: Vec<u128> = Vec::with_capacity(bases.len());
        let mut remainders: Vec<U512> = Vec::with_capacity(bases.len());
        let mut sum_q = 0u128;

        for scaled_b in &scaled_bases {
            let num = mul_num.checked_mul(*scaled_b).ok_or(Error::Internal)?;
            let (q, rem) = U512::div_rem(num, den_sum);
            let q_u128 = q.to_u128().ok_or(Error::Internal)?;
            sum_q = sum_q.checked_add(q_u128).ok_or(Error::Internal)?;
            q_vals.push(q_u128);
            remainders.push(rem);
        }

        let extra_steps = usize::try_from(total_minor.checked_sub(sum_q).ok_or(Error::Internal)?)
            .map_err(|_| Error::Internal)?;
        if extra_steps > 0 {
            let mut order: Vec<usize> = (0..bases.len()).collect();
            order.sort_by(|&a, &b| {
                remainders[b]
                    .cmp(&remainders[a])
                    .then_with(|| bases[b].1.cmp(&bases[a].1))
                    .then_with(|| bases[a].0.receipt_line_id.cmp(&bases[b].0.receipt_line_id))
            });
            for &idx in order.iter().take(extra_steps) {
                q_vals[idx] = q_vals[idx].checked_add(1).ok_or(Error::Internal)?;
            }
        }

        let mut allocated: Vec<ComputedLineAllocation> = Vec::with_capacity(bases.len());
        for ((line, _, basis_value), q_u128) in bases.iter().zip(q_vals) {
            let q_i128 = i128::try_from(q_u128).map_err(|_| Error::Internal)?;
            let allocated_amount = Decimal::try_from_i128_with_scale(q_i128, minor_units)
                .map_err(|_| Error::Internal)?;
            if allocated_amount >= AMOUNT_LIMIT {
                return Ok(Err(overflow_error(
                    charge_line,
                    "makes the allocated amount too large",
                )));
            }
            let Some(raw_delta) = allocated_amount.checked_div(line.received_quantity) else {
                return Ok(Err(overflow_error(
                    charge_line,
                    "produces a unit cost delta that is too large",
                )));
            };
            let delta = raw_delta.round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero);
            if delta >= AMOUNT_LIMIT {
                return Ok(Err(overflow_error(
                    charge_line,
                    "produces a unit cost delta that is too large",
                )));
            }
            allocated.push(ComputedLineAllocation {
                receipt_id: line.receipt_id,
                receipt_line_id: line.receipt_line_id,
                order_id: line.order_id,
                order_line_id: line.order_line_id,
                basis_value: *basis_value,
                allocated_amount,
                unit_cost_delta: delta,
            });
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
