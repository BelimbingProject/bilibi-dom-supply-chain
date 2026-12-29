//! The pieces every order write shares: Bilimbi's `OrderLine` changeset
//! rules, the header and line SQL, the history row and a status transition.
//! A child of `orders`, so it reads that module's columns and row mapping.
use super::{
    actor, charge_at, charge_json, event_from_row, from_row, line_at, line_change, line_json,
    saved, to_json, CHARGE_COLUMNS, COLUMNS, EVENT_COLUMNS, LINE_COLUMNS,
};
use crate::validate::{
    optional_non_negative, optional_text, quantity, required_text, Checks, INVALID,
    LINE_TOTAL_LIMIT,
};
use crate::{
    suppliers, tax_codes, AllocationMethod, FieldError, NewOrderCharge, NewOrderLine, Order,
    OrderCharge, OrderLine, OrderStatus, Outcome, Refusal,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tokio_postgres::types::ToSql;

/// Bilimbi `validate_supplier/3`: a supplier named on a draft is an active
/// supplier of this company. The company lock serializes this with
/// deactivation.
pub(crate) async fn active_supplier(
    client: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    supplier_id: i64,
) -> Result<std::result::Result<(), Refusal>> {
    Ok(
        match suppliers::get(client, tenant, company_id, supplier_id).await? {
            None => Err(Refusal::SupplierNotFound),
            Some(supplier) if !supplier.active => Err(Refusal::SupplierInactive),
            Some(_) => Ok(()),
        },
    )
}

/// A line as `OrderLine.changeset/2` accepts it, with the rate its tax code
/// has now.
#[derive(Clone, Default)]
pub(crate) struct ValidLine {
    pub(crate) requested_on: Option<String>,
    pub(crate) confirmed_on: Option<String>,
    pub(crate) description: String,
    pub(crate) external_item_ref: Option<String>,
    pub(crate) quantity: Decimal,
    pub(crate) already_billed_quantity: Decimal,
    pub(crate) unit: String,
    pub(crate) unit_price: Decimal,
    pub(crate) unit_weight: Option<Decimal>,
    pub(crate) tax_code_id: Option<i64>,
    pub(crate) tax_rate: Option<Decimal>,
    pub(crate) price_agreement_id: Option<i64>,
}

impl ValidLine {
    pub(crate) fn same_goods_as(&self, old: &OrderLine) -> bool {
        self.unit == old.unit
            && self.external_item_ref == old.external_item_ref
            && (old.external_item_ref.is_some() || self.description == old.description)
    }
}

pub(crate) fn pricing_revision(lines: &[ValidLine]) -> String {
    let facts: Vec<_> = lines
        .iter()
        .map(|line| {
            json!([
                line.unit_price.normalize().to_string(),
                line.tax_code_id,
                line.tax_rate.map(|rate| rate.normalize().to_string()),
                line.price_agreement_id,
            ])
        })
        .collect();
    let digest = Sha256::digest(json!(facts).to_string());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// numeric(20, 4): sixteen digits before the point.
const AMOUNT_LIMIT: Decimal = Decimal::from_parts(1_874_919_424, 2_328_306, 0, false, 0);
const NO_PRICE_AGREEMENT: &str = "No active price agreement matched this supplier, currency, item reference, and quantity; enter a unit price.";

fn unit_price(value: &str) -> std::result::Result<Decimal, FieldError> {
    let price = crate::validate::decimal("unit_price", value, 4)?
        .ok_or_else(|| FieldError::new("unit_price", crate::validate::BLANK))?;
    if price < Decimal::ZERO {
        return Err(FieldError::new(
            "unit_price",
            "must be greater than or equal to 0",
        ));
    }
    if price >= AMOUNT_LIMIT {
        return Err(FieldError::new("unit_price", "must be less than 1E+16"));
    }
    Ok(price)
}

/// A copied request price is an estimate, never a buyer's override.
#[derive(Clone, Copy)]
pub(crate) enum LineSource<'a> {
    Entered,
    Estimates,
    Replacement(&'a [OrderLine]),
}

/// Checks every line against the rules and the company's active tax codes,
/// each line's errors numbered from 1.
pub(crate) async fn validate_lines(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    checks: &mut Checks,
    lines: &[NewOrderLine],
    source: LineSource<'_>,
    ask: Option<crate::prices::PriceAsk<'_>>,
) -> Result<Vec<ValidLine>> {
    let previous = match source {
        LineSource::Replacement(lines) => Some(lines),
        _ => None,
    };
    let rates: HashMap<i64, Decimal> = tax_codes::list(client, tenant, company_id, true)
        .await?
        .into_iter()
        .map(|tax_code| (tax_code.id, tax_code.rate))
        .collect();
    let mut valid_lines = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        let external_item_ref = checks.take_line(
            number,
            optional_text("external_item_ref", &line.external_item_ref, 100),
        );
        let parsed_quantity = quantity("quantity", &line.quantity);
        let quantity_ok = parsed_quantity.is_ok();
        let line_quantity = checks.take_line(number, parsed_quantity);
        let (price, agreement) = if line.unit_price.trim().is_empty()
            || (matches!(source, LineSource::Estimates)
                && ask.is_some()
                && external_item_ref.is_some())
        {
            match (ask, external_item_ref.as_deref()) {
                (Some(ask), Some(item)) if quantity_ok => {
                    match crate::prices::quote(client, tenant, company_id, ask, item, line_quantity)
                        .await?
                    {
                        Ok(Some(quote)) => (quote.unit_price, Some(quote.price_agreement_id)),
                        Ok(None) if matches!(source, LineSource::Estimates) => {
                            (checks.take_line(number, unit_price(&line.unit_price)), None)
                        }
                        Ok(None) => (
                            checks.take_line(
                                number,
                                Err(FieldError::new("unit_price", NO_PRICE_AGREEMENT)),
                            ),
                            None,
                        ),
                        Err(error) => (checks.take_line(number, Err(error)), None),
                    }
                }
                (Some(_), Some(_)) => (Decimal::ZERO, None),
                _ => (
                    checks.take_line(
                        number,
                        Err(FieldError::new("unit_price", crate::validate::BLANK)),
                    ),
                    None,
                ),
            }
        } else {
            (checks.take_line(number, unit_price(&line.unit_price)), None)
        };
        let mut valid = ValidLine {
            requested_on: None,
            confirmed_on: None,
            description: checks
                .take_line(number, required_text("description", &line.description, 500)),
            external_item_ref,
            quantity: line_quantity,
            already_billed_quantity: checks
                .take_line(
                    number,
                    optional_non_negative("already_billed_quantity", &line.already_billed_quantity),
                )
                .unwrap_or_default(),
            unit: checks.take_line(number, required_text("unit", &line.unit, 20)),
            unit_price: price,
            unit_weight: checks.take_line(
                number,
                optional_non_negative("unit_weight", &line.unit_weight),
            ),
            tax_code_id: line.tax_code_id,
            tax_rate: None,
            price_agreement_id: agreement,
        };
        // Use the same continuity rule as billing and delivery notices.
        // A different item at this line number has no previous promise.
        let old = previous
            .and_then(|lines| lines.get(index))
            .filter(|old| valid.same_goods_as(old));
        valid.requested_on = match &line.requested_on {
            Some(raw) => checks.take_line(number, date("requested_on", raw)),
            None => old.and_then(|old| old.requested_on.clone()),
        };
        valid.confirmed_on = match &line.confirmed_on {
            Some(raw) => checks.take_line(number, date("confirmed_on", raw)),
            None => old.and_then(|old| old.confirmed_on.clone()),
        };
        if let Some(id) = line.tax_code_id {
            valid.tax_rate = checks.take_line(
                number,
                rates.get(&id).copied().map(Some).ok_or_else(|| {
                    FieldError::new("tax_code_id", "is not an active tax code of this company")
                }),
            );
        }
        if valid
            .quantity
            .checked_mul(valid.unit_price)
            .is_none_or(|line_total| line_total >= LINE_TOTAL_LIMIT)
        {
            checks.take_line(
                number,
                Err::<(), _>(FieldError::new(
                    "unit_price",
                    "makes the line total too large",
                )),
            );
        }
        valid_lines.push(valid);
    }
    if let Some(previous) = previous {
        keep_billing_history(checks, previous, &mut valid_lines);
    }
    Ok(valid_lines)
}

/// Draft edits and amendments replace the line IDs. Carry billing history
/// forward only when the same line number still names the same goods.
fn keep_billing_history(checks: &mut Checks, previous: &[OrderLine], lines: &mut [ValidLine]) {
    for (index, line) in lines.iter_mut().enumerate() {
        let billed = previous
            .get(index)
            .map(|old| old.already_billed_quantity)
            .unwrap_or_default();
        if !line.already_billed_quantity.is_zero() && line.already_billed_quantity != billed {
            checks.take_line(
                index + 1,
                Err::<(), _>(FieldError::new(
                    "already_billed_quantity",
                    "can only be set when the order is created",
                )),
            );
        }
        line.already_billed_quantity = billed;
    }
    for (index, old) in previous.iter().enumerate() {
        if !old.already_billed_quantity.is_zero()
            && !lines.get(index).is_some_and(|line| line.same_goods_as(old))
        {
            checks.take_line(
                index + 1,
                Err::<(), _>(FieldError::new(
                    "already_billed_quantity",
                    format!(
                        "belongs to line {}. Keep its item and unit in place.",
                        index + 1
                    ),
                )),
            );
        }
    }
}

/// An optional ISO date or an `is invalid` refusal of `field`.
pub(crate) fn date(
    field: &'static str,
    value: &str,
) -> std::result::Result<Option<String>, FieldError> {
    crate::validate::date(field, value).map_err(|_| FieldError::new(field, INVALID))
}

/// Inserts `valid` as the order's lines 1, 2, 3, ... (added by `amendment`
/// when given) and returns them; their `Change`s go on `changes`.
pub(crate) async fn insert_lines(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    order_id: i64,
    amendment: Option<i64>,
    valid: &[ValidLine],
    changes: &mut Vec<Change>,
) -> Result<Vec<OrderLine>> {
    let mut inserted = Vec::with_capacity(valid.len());
    for (index, line) in valid.iter().enumerate() {
        let number = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
        let row = sql
            .query_one(
                &format!(
                    "INSERT INTO supply_chain_purchasing_order_lines(tenant_id,company_id,order_id,amendment_id,line_number,description,external_item_ref,quantity,unit,unit_price,tax_code_id,tax_rate,price_agreement_id,unit_weight,already_billed_quantity,requested_on,confirmed_on) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16::text::date,$17::text::date) RETURNING {LINE_COLUMNS}"
                ),
                &[
                    &tenant, &company_id, &order_id, &amendment, &number, &line.description,
                    &line.external_item_ref, &line.quantity, &line.unit, &line.unit_price,
                    &line.tax_code_id, &line.tax_rate, &line.price_agreement_id, &line.unit_weight, &line.already_billed_quantity,
                    &line.requested_on, &line.confirmed_on,
                ],
            )
            .await?;
        let line = line_at(&row, 0)?;
        changes.push(line_change(order_id, None, &line));
        inserted.push(line);
    }
    Ok(inserted)
}

#[derive(Clone)]
pub(crate) struct ValidCharge {
    pub(crate) description: String,
    pub(crate) charge_type: Option<String>,
    pub(crate) supplier_id: Option<i64>,
    pub(crate) currency_code: String,
    pub(crate) amount: Decimal,
    pub(crate) allocation_method: AllocationMethod,
}

pub(crate) async fn validate_charges(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    checks: &mut Checks,
    charges: &[NewOrderCharge],
    default_currency: &str,
) -> Result<Vec<ValidCharge>> {
    let mut valid = Vec::with_capacity(charges.len());
    for (index, charge) in charges.iter().enumerate() {
        let number = index + 1;
        let description = checks.take_line(
            number,
            required_text("description", &charge.description, 500),
        );
        let charge_type = checks.take_line(
            number,
            optional_text("charge_type", &charge.charge_type, 100),
        );
        let raw_curr = if charge.currency_code.trim().is_empty() {
            default_currency
        } else {
            &charge.currency_code
        };
        let curr = checks.take_line(number, currency_code(raw_curr));
        let mut amount = quantity("amount", &charge.amount);
        if curr.len() == 3 {
            match crate::request_approval::check_currency_read(client, scope, &curr).await? {
                Ok(currency) => {
                    amount = amount.and_then(|amount| {
                        crate::validate::in_currency(
                            "amount",
                            amount,
                            &currency.code,
                            currency.minor_units,
                        )
                    });
                }
                Err(refusal) => {
                    checks.take_line(
                        number,
                        Err::<(), _>(FieldError::new("currency_code", refusal.message())),
                    );
                }
            }
        }
        let amount = checks.take_line(number, amount);
        let method = if charge.allocation_method.trim().is_empty() {
            AllocationMethod::Value
        } else {
            match AllocationMethod::parse(&charge.allocation_method) {
                Some(m) => m,
                None => {
                    checks.take_line(
                        number,
                        Err::<(), _>(FieldError::new("allocation_method", INVALID)),
                    );
                    AllocationMethod::Value
                }
            }
        };
        if let Some(sid) = charge.supplier_id {
            if active_supplier(client, scope.tenant(), company_id, sid)
                .await?
                .is_err()
            {
                checks.take_line(
                    number,
                    Err::<(), _>(FieldError::new("supplier_id", "is not an active supplier")),
                );
            }
        }
        valid.push(ValidCharge {
            description,
            charge_type,
            supplier_id: charge.supplier_id,
            currency_code: curr,
            amount,
            allocation_method: method,
        });
    }
    Ok(valid)
}

pub(crate) async fn mark_charge_currencies(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    charges: &[ValidCharge],
) -> Result<std::result::Result<(), Refusal>> {
    let currencies = crate::request_approval::currencies()?;
    for (index, charge) in charges.iter().enumerate() {
        if let Err(refusal) = currencies.check(tx, scope, &charge.currency_code).await? {
            return Ok(Err(Refusal::Invalid(vec![FieldError {
                field: "currency_code",
                line: Some(index + 1),
                message: refusal.message().into(),
            }])));
        }
    }
    Ok(Ok(()))
}

pub(crate) async fn insert_charges(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    order_id: i64,
    valid: &[ValidCharge],
    changes: &mut Vec<Change>,
) -> Result<Vec<OrderCharge>> {
    let mut inserted = Vec::with_capacity(valid.len());
    for (index, charge) in valid.iter().enumerate() {
        let number = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
        let method = charge.allocation_method.as_str();
        let row = sql
            .query_one(
                &format!(
                    "INSERT INTO supply_chain_purchasing_order_charges(tenant_id,company_id,order_id,line_number,description,charge_type,supplier_id,currency_code,amount,allocation_method) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING {CHARGE_COLUMNS}"
                ),
                &[
                    &tenant, &company_id, &order_id, &number, &charge.description,
                    &charge.charge_type, &charge.supplier_id, &charge.currency_code,
                    &charge.amount, &method,
                ],
            )
            .await?;
        let saved = charge_at(&row, 0)?;
        changes.push(Change {
            kind: "supply_chain.purchasing.order_charge".into(),
            id: saved.id,
            old: json!({}),
            new: charge_json(order_id, &saved),
        });
        inserted.push(saved);
    }
    Ok(inserted)
}

pub(crate) async fn delete_draft_charges(
    sql: &tokio_postgres::Transaction<'_>,
    order: &Order,
    changes: &mut Vec<Change>,
) -> Result<()> {
    sql.execute(
        "DELETE FROM supply_chain_purchasing_order_charges WHERE order_id=$1",
        &[&order.id],
    )
    .await?;
    for charge in &order.charges {
        changes.push(Change {
            kind: "supply_chain.purchasing.order_charge".into(),
            id: charge.id,
            old: charge_json(order.id, charge),
            new: json!({}),
        });
    }
    Ok(())
}

/// Inserts the order header and returns it; the trigger numbers it and the
/// status defaults to draft.
pub(crate) async fn insert_header(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    request_id: Option<i64>,
    supplier_id: i64,
    currency_code: &str,
    amendable: &Amendable,
    actor: (i64, Option<i64>),
    custom_fields: &serde_json::Value,
    opening_reference: Option<&str>,
) -> Result<Order> {
    let row = sql
        .query_one(
            &format!(
                "INSERT INTO supply_chain_purchasing_orders(tenant_id,company_id,purchase_request_id,supplier_id,currency_code,reference,notes,expected_on,created_by_user_id,created_by_impersonator_id,custom_fields,opening,opening_reference,deliver_to,inserted_at,updated_at) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::date,$9,$10,$11,$12::text IS NOT NULL,$12,$13,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING {COLUMNS}"
            ),
            &[
                &tenant, &company_id, &request_id, &supplier_id, &currency_code,
                &amendable.reference, &amendable.notes, &amendable.expected_on, &actor.0, &actor.1,
                custom_fields, &opening_reference, &amendable.deliver_to,
            ],
        )
        .await?;
    from_row(&row)
}

/// The facts an amendment may change (Bilimbi `amendable_changeset/2`).
#[derive(Clone, Default)]
pub(crate) struct Amendable {
    pub(crate) deliver_to: Option<String>,
    pub(crate) reference: Option<String>,
    pub(crate) notes: Option<String>,
    pub(crate) expected_on: Option<String>,
}
impl Amendable {
    pub(crate) fn of(order: &Order) -> Self {
        Self {
            deliver_to: order.deliver_to.clone(),
            reference: order.reference.clone(),
            notes: order.notes.clone(),
            expected_on: order.expected_on.clone(),
        }
    }
    /// Applies the given values, checking each; `None` keeps the current one.
    pub(crate) fn apply(
        &mut self,
        checks: &mut Checks,
        reference: Option<&str>,
        notes: Option<&str>,
        expected_on: Option<&str>,
        deliver_to: Option<&str>,
    ) {
        if let Some(value) = deliver_to {
            self.deliver_to = checks.take(optional_text("deliver_to", value, 500));
        }
        if let Some(value) = reference {
            self.reference = checks.take(optional_text("reference", value, 100));
        }
        if let Some(value) = notes {
            self.notes = checks.take(optional_text("notes", value, 1000));
        }
        if let Some(value) = expected_on {
            self.expected_on = checks.take(date("expected_on", value));
        }
    }
}

/// A currency code: trimmed, upper-cased, three letters.
pub(crate) fn currency_code(value: &str) -> std::result::Result<String, FieldError> {
    let value = value.trim().to_uppercase();
    if value.is_empty() {
        return Err(FieldError::new("currency_code", crate::validate::BLANK));
    }
    if value.len() == 3 && value.bytes().all(|c| c.is_ascii_uppercase()) {
        Ok(value)
    } else {
        Err(FieldError::new(
            "currency_code",
            crate::validate::INVALID_FORMAT,
        ))
    }
}

/// Appends the history row for `order` having become its current status
/// from `from`; the database stamps its time with `clock_timestamp()`.
pub(crate) async fn insert_event(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    order: &Order,
    from: Option<OrderStatus>,
    actor: (i64, Option<i64>),
    reason: Option<&str>,
) -> Result<Change> {
    let row = sql
        .query_one(
            &format!(
                "INSERT INTO supply_chain_purchasing_order_events(tenant_id,company_id,order_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {EVENT_COLUMNS}"
            ),
            &[
                &tenant, &company_id, &order.id, &from.map(OrderStatus::as_str),
                &order.status.as_str(), &actor.0, &actor.1, &reason,
            ],
        )
        .await?;
    let event = event_from_row(&row)?;
    Ok(Change {
        kind: "supply_chain.purchasing.order_event".into(),
        id: event.id,
        old: json!({}),
        new: json!({
            "id": event.id, "order_id": order.id,
            "from_status": event.from_status.map(OrderStatus::as_str),
            "to_status": event.to_status.as_str(), "actor_user_id": event.actor_user_id,
            "actor_impersonator_id": event.actor_impersonator_id, "reason": event.reason,
        }),
    })
}

/// The lifecycle columns a transition sets, beside the status. `$4` is the acting user.
#[derive(Clone, Copy)]
pub(crate) enum Stamps {
    None,
    Submitted,
    DirectConfirmed,
    DirectAmended,
    Resubmitted,
    Approved,
    Returned,
    AmendmentReturned,
    Sent,
    Closed,
    Reopened,
    Cancelled,
}
impl Stamps {
    fn sql(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Submitted => ",submitted_by_user_id=$4,submitted_at=clock_timestamp() AT TIME ZONE 'UTC'",
            Self::DirectConfirmed => ",submitted_by_user_id=$4,submitted_at=clock_timestamp() AT TIME ZONE 'UTC',approved_by_user_id=NULL,approved_at=NULL,sent_at=NULL,approval_request_id=NULL,approval_pending=false,version=version+1",
            Self::DirectAmended => ",submitted_by_user_id=$4,submitted_at=clock_timestamp() AT TIME ZONE 'UTC',approved_by_user_id=NULL,approved_at=NULL,sent_at=NULL,approval_request_id=NULL,approval_pending=false,version=version+1",
            Self::Resubmitted => ",submitted_by_user_id=$4,submitted_at=clock_timestamp() AT TIME ZONE 'UTC',approved_by_user_id=NULL,approved_at=NULL,sent_at=NULL,approval_pending=false,version=version+1",
            Self::Approved => ",approved_by_user_id=$4,approved_at=clock_timestamp() AT TIME ZONE 'UTC',approval_pending=false,version=version+1",
            Self::Returned => ",submitted_by_user_id=NULL,submitted_at=NULL,approval_pending=false,version=version+1",
            Self::AmendmentReturned => ",approval_pending=false,version=version+1",
            Self::Sent => ",sent_at=clock_timestamp() AT TIME ZONE 'UTC'",
            Self::Closed => ",closed_at=clock_timestamp() AT TIME ZONE 'UTC'",
            Self::Reopened => ",closed_at=NULL",
            Self::Cancelled => ",cancelled_at=clock_timestamp() AT TIME ZONE 'UTC'",
        }
    }
}

/// One status transition and its history row, inside a `mutate` closure.
/// Returns the updated header (its lines are those of `current`).
pub(crate) async fn transition_in(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    current: &Order,
    to: OrderStatus,
    stamps: Stamps,
    actor: (i64, Option<i64>),
    reason: Option<&str>,
    changes: &mut Vec<Change>,
) -> Result<Order> {
    let stamps = stamps.sql();
    let status = to.as_str();
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&company_id, &current.id, &status];
    if stamps.contains("$4") {
        params.push(&actor.0);
    }
    let row = sql
        .query_one(
            &format!(
                "UPDATE supply_chain_purchasing_orders SET status=$3{stamps},confirmation_requested=false,updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
            ),
            &params,
        )
        .await?;
    let mut updated = from_row(&row)?;
    updated.lines = current.lines.clone();
    changes.push(Change {
        kind: "supply_chain.purchasing.order".into(),
        id: updated.id,
        old: to_json(current),
        new: to_json(&updated),
    });
    changes.push(
        insert_event(
            sql,
            tenant,
            company_id,
            &updated,
            Some(current.status),
            actor,
            reason,
        )
        .await?,
    );
    Ok(updated)
}

/// A whole transition as one mutation, answering the saved order.
pub(crate) async fn transition(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    current: Order,
    to: OrderStatus,
    stamps: Stamps,
    reason: Option<String>,
) -> Result<Outcome<Order>> {
    let tenant = scope.tenant();
    let actor = actor(scope);
    let order_id = current.id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            transition_in(
                sql,
                tenant,
                company_id,
                &current,
                to,
                stamps,
                actor,
                reason.as_deref(),
                &mut changes,
            )
            .await?;
            Ok(((), changes))
        })
    })
    .await?;
    saved(tx, scope, company_id, order_id).await
}

/// Updates one line's received quantity, inside a `mutate` closure.
pub(crate) async fn set_received(
    sql: &tokio_postgres::Transaction<'_>,
    order_id: i64,
    line: &OrderLine,
    received: Decimal,
    changes: &mut Vec<Change>,
) -> Result<OrderLine> {
    let row = sql
        .query_one(
            &format!(
                "UPDATE supply_chain_purchasing_order_lines SET received_quantity=$3 WHERE order_id=$1 AND id=$2 RETURNING {LINE_COLUMNS}"
            ),
            &[&order_id, &line.id, &received],
        )
        .await?;
    let updated = line_at(&row, 0)?;
    changes.push(line_change(order_id, Some(line), &updated));
    Ok(updated)
}

/// Supersedes every current line of the order by `amendment`, inside a
/// `mutate` closure.
pub(crate) async fn supersede_lines(
    sql: &tokio_postgres::Transaction<'_>,
    order: &Order,
    amendment: i64,
    changes: &mut Vec<Change>,
) -> Result<()> {
    let rows = sql
        .query(
            &format!(
                "UPDATE supply_chain_purchasing_order_lines SET superseded_by_amendment_id=$2 \
                 WHERE order_id=$1 AND superseded_by_amendment_id IS NULL RETURNING {LINE_COLUMNS}"
            ),
            &[&order.id, &amendment],
        )
        .await?;
    for row in &rows {
        let updated = line_at(row, 0)?;
        let old = order.lines.iter().find(|line| line.id == updated.id);
        changes.push(line_change(order.id, old, &updated));
    }
    Ok(())
}

/// Deletes a draft's lines, as Bilimbi's `replace_lines/4` does before
/// inserting the new ones, inside a `mutate` closure.
pub(crate) async fn delete_draft_lines(
    sql: &tokio_postgres::Transaction<'_>,
    order: &Order,
    changes: &mut Vec<Change>,
) -> Result<()> {
    sql.execute(
        "DELETE FROM supply_chain_purchasing_order_lines WHERE order_id=$1",
        &[&order.id],
    )
    .await?;
    for line in &order.lines {
        changes.push(Change {
            kind: "supply_chain.purchasing.order_line".into(),
            id: line.id,
            old: line_json(order.id, line),
            new: json!({}),
        });
    }
    Ok(())
}

/// Updates a draft's header, or applies an amendment's facts with its count,
/// inside a `mutate` closure.
pub(crate) async fn update_header(
    sql: &tokio_postgres::Transaction<'_>,
    company_id: i64,
    current: &Order,
    supplier_id: i64,
    currency_code: &str,
    amendable: &Amendable,
    amendment_count: i32,
    custom_fields: &serde_json::Value,
    changes: &mut Vec<Change>,
) -> Result<Order> {
    let row = sql
        .query_one(
            &format!(
                "UPDATE supply_chain_purchasing_orders SET supplier_id=$3,currency_code=$4,reference=$5,notes=$6,expected_on=$7::text::date,amendment_count=$8,custom_fields=$9,deliver_to=$10,confirmation_requested=false,updated_at=now() AT TIME ZONE 'UTC' \
                 WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
            ),
            &[
                &company_id, &current.id, &supplier_id, &currency_code,
                &amendable.reference, &amendable.notes, &amendable.expected_on, &amendment_count,
                custom_fields, &amendable.deliver_to,
            ],
        )
        .await?;
    let mut updated = from_row(&row)?;
    updated.lines = current.lines.clone();
    changes.push(Change {
        kind: "supply_chain.purchasing.order".into(),
        id: updated.id,
        old: to_json(current),
        new: to_json(&updated),
    });
    Ok(updated)
}
