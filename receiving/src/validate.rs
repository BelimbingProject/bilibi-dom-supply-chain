//! Bilimbi Receipt/ReceiptLine/Setting changeset rules, private to Receiving.
use crate::{FieldError, NewReceiptLine, ReceiptLine, Refusal};
use bilibi_supply_chain_purchasing::{ReceiptSource, ReceiptSourceLine};
use rust_decimal::Decimal;
use std::collections::HashSet;

type Check<T> = std::result::Result<T, FieldError>;

pub(crate) fn text(
    field: &'static str,
    value: &str,
    max: usize,
    required: bool,
) -> Check<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return if required {
            Err(FieldError::new(field, "is required"))
        } else {
            Ok(None)
        };
    }
    if value.chars().count() > max {
        return Err(FieldError::new(
            field,
            format!("can have at most {max} characters"),
        ));
    }
    Ok(Some(value.into()))
}

pub(crate) fn number(field: &'static str, value: &str, default_zero: bool) -> Check<Decimal> {
    let value = value.trim();
    let n = if value.is_empty() && default_zero {
        Decimal::ZERO
    } else {
        if value.is_empty() {
            return Err(FieldError::new(field, "is required"));
        }
        // Ecto accepts exponent notation, but not Rust's digit separators.
        // Check the mantissa exactly before from_scientific, whose base
        // parser otherwise rounds excess precision before applying the exponent.
        let invalid = || FieldError::new(field, "is not valid");
        if value.contains('_') {
            return Err(invalid());
        }
        let mantissa = value.split(['e', 'E']).next().ok_or_else(invalid)?;
        let exact = Decimal::from_str_exact(mantissa).map_err(|_| invalid())?;
        if mantissa.len() == value.len() {
            exact
        } else {
            let exponent = &value[mantissa.len() + 1..];
            let digits = exponent
                .strip_prefix('+')
                .or_else(|| exponent.strip_prefix('-'))
                .unwrap_or(exponent);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            Decimal::from_scientific(value).map_err(|_| invalid())?
        }
    };
    if n < Decimal::ZERO {
        return Err(FieldError::new(field, "cannot be negative"));
    }
    if n >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new(field, "is too large"));
    }
    if n.round_dp(4) != n {
        return Err(FieldError::new(field, "can have at most 4 decimal places"));
    }
    Ok(n)
}

pub(crate) fn tolerance(value: &str) -> Check<Decimal> {
    let n = number("over_receipt_tolerance_percent", value, false)?;
    if n > Decimal::ONE_HUNDRED {
        Err(FieldError::new(
            "over_receipt_tolerance_percent",
            "cannot be more than 100",
        ))
    } else {
        Ok(n)
    }
}

/// Validate bytes before slicing: non-ASCII input must refuse, not panic.
pub(crate) fn date(field: &'static str, value: &str) -> Check<String> {
    let value = value.trim();
    let invalid = || FieldError::new(field, "is not valid");
    if value.is_empty() {
        return Err(FieldError::new(field, "is required"));
    }
    let b = value.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || b.iter()
            .enumerate()
            .any(|(i, c)| i != 4 && i != 7 && !c.is_ascii_digit())
    {
        return Err(invalid());
    }
    let y: u32 = value[..4].parse().map_err(|_| invalid())?;
    let m: u32 = value[5..7].parse().map_err(|_| invalid())?;
    let d: u32 = value[8..].parse().map_err(|_| invalid())?;
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if y == 0 || d == 0 || d > days {
        Err(invalid())
    } else {
        Ok(value.into())
    }
}

#[derive(Default)]
pub(crate) struct Checks(Vec<FieldError>);
impl Checks {
    pub(crate) fn take<T: Default>(&mut self, check: Check<T>) -> T {
        match check {
            Ok(v) => v,
            Err(e) => {
                self.0.push(e);
                T::default()
            }
        }
    }
    fn line<T: Default>(&mut self, index: usize, check: Check<T>) -> T {
        self.take(check.map_err(|mut e| {
            e.line = Some(index);
            e
        }))
    }
    pub(crate) fn finish(self) -> std::result::Result<(), Refusal> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Invalid(self.0))
        }
    }
}

/// The web form skips untouched rows but still shows purchase order line numbers.
/// Agent field paths and saved receipt lines use positions in the submitted list.
pub(crate) fn draft_lines(
    scope: &bilibi_tenancy::Scope,
    order: &ReceiptSource,
    inputs: &[NewReceiptLine],
    tolerance: Decimal,
) -> std::result::Result<Vec<ReceiptLine>, Refusal> {
    let mut result = lines(order, inputs, tolerance);
    if scope.channel() == bilibi_tenancy::Channel::Web {
        if let Err(Refusal::Invalid(errors)) = &mut result {
            for error in errors {
                if let Some(row) = error.line.and_then(|n| inputs.get(n - 1)) {
                    if let Some(source) = order.lines.iter().find(|l| l.id == row.order_line_id) {
                        error.line = usize::try_from(source.line_number).ok();
                    }
                }
            }
        }
    }
    result
}

/// Show the largest quantity the person can enter, including the tolerance.
/// A fractional limit must never round up beyond what the order accepts.
pub(crate) fn over_limit(
    line: &ReceiptSourceLine,
    accepted: Decimal,
    ceiling: Decimal,
    tolerance: Decimal,
) -> String {
    let remaining = (ceiling - line.received_quantity)
        .max(Decimal::ZERO)
        // money-rounding: a quantity limit must fit four places without exceeding the ceiling.
        .trunc_with_scale(4)
        .normalize();
    format!(
        "for {} must be {remaining} or less ({} entered, {}% tolerance)",
        line.description,
        accepted.normalize(),
        tolerance.normalize()
    )
}

pub(crate) fn lines(
    order: &ReceiptSource,
    inputs: &[NewReceiptLine],
    tolerance: Decimal,
) -> std::result::Result<Vec<ReceiptLine>, Refusal> {
    if inputs.is_empty() {
        return Err(Refusal::NoLines);
    }
    // Bilimbi refuses a repeated order line on its own, before any line rule.
    let mut seen = HashSet::new();
    if !inputs.iter().all(|input| seen.insert(input.order_line_id)) {
        return Err(Refusal::Invalid(vec![FieldError::new(
            "lines",
            "cannot repeat an order line",
        )]));
    }
    let mut checks = Checks::default();
    let mut valid = Vec::new();
    for (i, input) in inputs.iter().enumerate() {
        let line_number = i + 1;
        let Some(line) = order.lines.iter().find(|l| l.id == input.order_line_id) else {
            checks.line(
                line_number,
                Err::<(), _>(FieldError::new(
                    "order_line_id",
                    "is not a current line of this order",
                )),
            );
            continue;
        };
        let before = checks.0.len();
        let received = checks.line(
            line_number,
            number("received_quantity", &input.received_quantity, true),
        );
        let rejected = checks.line(
            line_number,
            number("rejected_quantity", &input.rejected_quantity, true),
        );
        let rejection_reason = checks.line(
            line_number,
            text("rejection_reason", &input.rejection_reason, 500, false),
        );
        let unit_weight = if input.unit_weight.trim().is_empty() {
            line.unit_weight
        } else {
            Some(checks.line(
                line_number,
                number("unit_weight", &input.unit_weight, false),
            ))
        };
        // The quantity rules and then the tolerance apply only to an
        // otherwise valid line, and only the first that fails is reported,
        // as Bilimbi's `validate_quantities/1` and `within_tolerance/3`.
        if checks.0.len() == before {
            let ceiling = line.quantity * (Decimal::ONE_HUNDRED + tolerance) / Decimal::ONE_HUNDRED;
            let refusal = if received + rejected <= Decimal::ZERO {
                Some(FieldError::new(
                    "received_quantity",
                    "or rejected quantity must be greater than 0",
                ))
            } else if rejected > Decimal::ZERO && rejection_reason.is_none() {
                Some(FieldError::new(
                    "rejection_reason",
                    "is required when goods are rejected",
                ))
            } else if rejected == Decimal::ZERO && rejection_reason.is_some() {
                Some(FieldError::new(
                    "rejection_reason",
                    "applies only to rejected goods",
                ))
            } else if line.received_quantity + received > ceiling {
                Some(FieldError::new(
                    "received_quantity",
                    over_limit(line, received, ceiling, tolerance),
                ))
            } else {
                None
            };
            if let Some(error) = refusal {
                checks.line(line_number, Err::<(), _>(error));
            }
        }
        valid.push(ReceiptLine {
            id: 0,
            line_number: i32::try_from(line_number).unwrap_or(i32::MAX),
            order_line_id: line.id,
            order_line_number: line.line_number,
            description: line.description.clone(),
            unit: line.unit.clone(),
            ordered_quantity: line.quantity,
            unit_price: line.unit_price,
            unit_weight,
            received_quantity: received,
            rejected_quantity: rejected,
            rejection_reason,
        });
    }
    checks.finish()?;
    Ok(valid)
}

/// Both the facade and the web contract use these form labels. Unknown keys
/// can come from the contract and must not appear in the message.
pub(crate) fn field_message(field: &str, line: Option<usize>, message: &str) -> String {
    let label = match field {
        "allocation_method" => "Allocation method",
        "amount" => "Amount",
        "charge_type" => "Charge type",
        "charges" => "Charges",
        "company_id" => "Company",
        "currency_code" => "Currency",
        "description" => "Description",
        "effective_on" => "Effective on",
        "files" => "Photos or files",
        "line_id" => "Order line",
        "lines" => "Lines",
        "notes" => "Notes",
        "order_id" => "Purchase order",
        "order_line_id" => "Order line",
        "over_receipt_tolerance_percent" => "Tolerance",
        "quantity" => "Quantity",
        "reason" => "Reason",
        "receipt_id" => "Goods receipt",
        "receipt_ids" => "Goods receipts",
        "received_on" => "Received on",
        "received_quantity" => "Accepted quantity",
        "reference" => "Reference",
        "rejected_quantity" => "Rejected quantity",
        "rejection_reason" => "Rejection reason",
        "supplier_id" => "Supplier",
        "supplier_reference" => "Delivery order number",
        "unit" => "Unit",
        "unit_weight" => "Unit weight",
        _ => "Value",
    };
    let text = bilibi_ui::summary_sentence(label, message);
    match line {
        Some(number) => format!("Line {number}: {text}"),
        None => text,
    }
}
