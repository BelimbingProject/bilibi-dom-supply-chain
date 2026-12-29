//! The one place Purchasing works out money. A line is quantity times unit
//! price, rounded half away from zero to the currency's decimals; its tax is
//! worked out from that rounded line and rounded the same way; totals add the
//! rounded figures. Pages, previews, the port, order events and the portal
//! all read what this module sets, so they cannot disagree. Private to the
//! facade.
use crate::{Order, OrderLine, Request};
use bilibi_database::Result;
use bilibi_tenancy::Scope;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::HashMap;
use tokio_postgres::GenericClient;

/// The decimals of a currency Core does not know, and those every page showed
/// before amounts followed their currency.
pub(crate) const DEFAULT_MINOR_UNITS: u32 = 2;

pub(crate) fn round(amount: Decimal, minor_units: u32) -> Decimal {
    let mut rounded =
        amount.round_dp_with_strategy(minor_units, RoundingStrategy::MidpointAwayFromZero);
    rounded.rescale(minor_units);
    rounded
}

pub(crate) fn line_total(quantity: Decimal, unit_price: Decimal, minor_units: u32) -> Decimal {
    round(quantity.saturating_mul(unit_price), minor_units)
}

/// The tax on an already rounded line.
fn tax_amount(line_total: Decimal, tax_rate: Option<Decimal>, minor_units: u32) -> Decimal {
    let tax = tax_rate.map_or(Decimal::ZERO, |rate| {
        line_total
            .saturating_mul(rate)
            .checked_div(Decimal::ONE_HUNDRED)
            .unwrap_or(Decimal::MAX)
    });
    round(tax, minor_units)
}

/// The sums of rounded lines and of their rounded tax.
#[derive(Clone, Copy, Default)]
pub(crate) struct Totals {
    pub(crate) subtotal: Decimal,
    pub(crate) tax_total: Decimal,
    pub(crate) total: Decimal,
}
impl Totals {
    /// Adds one line and answers its `line_total` and `tax_amount`.
    pub(crate) fn add(
        &mut self,
        quantity: Decimal,
        unit_price: Decimal,
        tax_rate: Option<Decimal>,
        minor_units: u32,
    ) -> (Decimal, Decimal) {
        let line = line_total(quantity, unit_price, minor_units);
        let tax = tax_amount(line, tax_rate, minor_units);
        self.subtotal = self.subtotal.saturating_add(line);
        self.tax_total = self.tax_total.saturating_add(tax);
        self.total = self.subtotal.saturating_add(self.tax_total);
        (line, tax)
    }
}

/// Sets the lines' money and answers their totals.
pub(crate) fn price_lines(lines: &mut [OrderLine], minor_units: u32) -> Totals {
    let mut totals = Totals {
        subtotal: round(Decimal::ZERO, minor_units),
        tax_total: round(Decimal::ZERO, minor_units),
        total: round(Decimal::ZERO, minor_units),
    };
    for line in lines {
        (line.line_total, line.tax_amount) =
            totals.add(line.quantity, line.unit_price, line.tax_rate, minor_units);
    }
    totals
}

/// Each currency's decimals, read once per code.
#[derive(Default)]
pub(crate) struct MinorUnits(HashMap<String, u32>);
impl MinorUnits {
    pub(crate) async fn of(
        &mut self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        code: &str,
    ) -> Result<u32> {
        if let Some(units) = self.0.get(code) {
            return Ok(*units);
        }
        let units = crate::request_approval::currencies()?
            .get(client, scope, code)
            .await?
            .map_or(DEFAULT_MINOR_UNITS, |currency| currency.minor_units);
        self.0.insert(code.to_owned(), units);
        Ok(units)
    }
}

/// The sort key for order alias `o`, before paging. PostgreSQL numeric
/// round uses the same tie rule as `round`. Tax starts from the rounded line.
pub(crate) fn order_total_sql() -> String {
    format!(
        "COALESCE(
            (SELECT k.total FROM supply_chain_purchasing_order_kept_totals k
             WHERE k.tenant_id=o.tenant_id AND k.order_id=o.id AND o.status<>'draft'
               AND o.submitted_at IS NOT DISTINCT FROM k.submitted_at),
            (SELECT SUM(net + round(net * rate * 0.01, places))
             FROM (
                 SELECT round(l.quantity * l.unit_price, places) AS net,
                        COALESCE(l.tax_rate, 0) AS rate, places
                 FROM supply_chain_purchasing_order_lines l
                 CROSS JOIN (SELECT COALESCE(
                     (SELECT minor_units FROM currencies WHERE code=upper(trim(o.currency_code))),
                     {DEFAULT_MINOR_UNITS}) AS places) currency
                 WHERE l.order_id=o.id AND l.tenant_id=o.tenant_id
                   AND l.superseded_by_amendment_id IS NULL
             ) priced),
            0)"
    )
}

/// Sets the money of each order from its current lines. An order that left
/// draft before rounding keeps the totals people saw then (migration 010),
/// for as long as it keeps that submission.
pub(crate) async fn price_orders(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    orders: &mut [Order],
) -> Result<()> {
    let ids: Vec<i64> = orders.iter().map(|order| order.id).collect();
    let kept: HashMap<i64, Totals> = client
        .query(
            "SELECT k.order_id,k.subtotal,k.tax_total,k.total \
             FROM supply_chain_purchasing_order_kept_totals k \
             JOIN supply_chain_purchasing_orders o ON o.id=k.order_id \
             WHERE k.tenant_id=$1 AND k.order_id = ANY($2) AND o.status<>'draft' \
             AND o.submitted_at IS NOT DISTINCT FROM k.submitted_at",
            &[&scope.tenant(), &ids],
        )
        .await?
        .iter()
        .map(|row| {
            Ok((
                row.try_get(0)?,
                Totals {
                    subtotal: row.try_get(1)?,
                    tax_total: row.try_get(2)?,
                    total: row.try_get(3)?,
                },
            ))
        })
        .collect::<Result<_>>()?;
    let mut units = MinorUnits::default();
    for order in orders {
        for charge in &mut order.charges {
            charge.minor_units = units.of(client, scope, &charge.currency_code).await?;
        }
        let kept = kept.get(&order.id).copied();
        order.minor_units = match kept {
            Some(_) => DEFAULT_MINOR_UNITS,
            None => units.of(client, scope, &order.currency_code).await?,
        };
        let worked_out = price_lines(&mut order.lines, order.minor_units);
        let totals = kept.unwrap_or(worked_out);
        order.subtotal = totals.subtotal;
        order.tax_total = totals.tax_total;
        order.total = totals.total;
    }
    Ok(())
}

/// Sets the decimals each request's estimate is rounded to: its currency's,
/// or its company's base currency when it names none.
pub(crate) async fn price_requests(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    requests: &mut [Request],
) -> Result<()> {
    let mut units = MinorUnits::default();
    let mut bases: HashMap<i64, u32> = HashMap::new();
    for request in requests {
        request.minor_units = match (&request.currency_code, bases.get(&request.company_id)) {
            (Some(code), _) => units.of(client, scope, code).await?,
            (None, Some(base)) => *base,
            (None, None) => {
                let base =
                    crate::request_approval::base_currency(client, scope, request.company_id)
                        .await?
                        .map_or(DEFAULT_MINOR_UNITS, |currency| currency.minor_units);
                bases.insert(request.company_id, base);
                base
            }
        };
    }
    Ok(())
}

/// The amount text an approval round opened before rounding was saved with
/// (migration 010), while the request is still at that version.
pub(crate) async fn kept_amount(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    request: &Request,
) -> Result<Option<String>> {
    Ok(client
        .query_opt(
            "SELECT amount FROM supply_chain_purchasing_request_kept_amounts \
             WHERE tenant_id=$1 AND request_id=$2 AND version=$3",
            &[&tenant, &request.id, &request.version],
        )
        .await?
        .map(|row| row.try_get(0))
        .transpose()?)
}
