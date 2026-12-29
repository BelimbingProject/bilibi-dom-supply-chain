//! Validation rules for transfer orders, shipments, receipts and settings.
use crate::{
    FieldError, NewReceiptLine, NewShipmentLine, NewTransferOrderLine, Refusal, TransferOrder,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};

pub(crate) type Check<T> = std::result::Result<T, FieldError>;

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
    if value.chars().any(char::is_control) {
        return Err(FieldError::new(field, "cannot contain control characters"));
    }
    Ok(Some(value.to_owned()))
}

pub(crate) fn multiline_text(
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
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r')
    {
        return Err(FieldError::new(field, "cannot contain control characters"));
    }
    Ok(Some(value.to_owned()))
}

pub(crate) fn location_code(
    field: &'static str,
    value: &str,
    required: bool,
) -> Check<Option<String>> {
    let normalized = value.trim().to_uppercase();
    if normalized.is_empty() {
        return if required {
            Err(FieldError::new(field, "is required"))
        } else {
            Ok(None)
        };
    }
    if normalized.chars().count() > 64 {
        return Err(FieldError::new(field, "can have at most 64 characters"));
    }
    if normalized.chars().any(char::is_control) {
        return Err(FieldError::new(field, "cannot contain control characters"));
    }
    Ok(Some(normalized))
}

pub(crate) fn positive_quantity(field: &'static str, value: &str) -> Check<Decimal> {
    let value = value.trim();
    if value.is_empty() {
        return Err(FieldError::new(field, "is required"));
    }
    let invalid = || FieldError::new(field, "is not valid");
    if value.contains('_') {
        return Err(invalid());
    }
    let mantissa = value.split(['e', 'E']).next().ok_or_else(invalid)?;
    let exact = Decimal::from_str_exact(mantissa).map_err(|_| invalid())?;
    let n = if mantissa.len() == value.len() {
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
    };
    if n <= Decimal::ZERO {
        return Err(FieldError::new(field, "must be greater than 0"));
    }
    if n >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new(field, "is too large"));
    }
    if n.round_dp(4) != n {
        return Err(FieldError::new(field, "can have at most 4 decimal places"));
    }
    Ok(n)
}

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
        Ok(value.to_owned())
    }
}

pub(crate) fn optional_date(field: &'static str, value: Option<&str>) -> Check<Option<String>> {
    match value {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => date(field, raw).map(Some),
    }
}

#[derive(Default)]
pub(crate) struct Checks(pub(crate) Vec<FieldError>);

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

    pub(crate) fn line<T: Default>(&mut self, index: usize, check: Check<T>) -> T {
        self.take(check.map_err(|mut e| {
            e.line = Some(index);
            e
        }))
    }

    pub(crate) fn push(&mut self, error: FieldError) {
        self.0.push(error);
    }

    pub(crate) fn finish(self) -> std::result::Result<(), Refusal> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Invalid(self.0))
        }
    }
}

pub(crate) struct ValidOrderLine {
    pub line_number: i32,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub ordered_quantity: Decimal,
}

pub(crate) fn order_lines(
    inputs: &[NewTransferOrderLine],
) -> std::result::Result<Vec<ValidOrderLine>, Refusal> {
    if inputs.is_empty() {
        return Err(Refusal::NoLines);
    }
    let mut checks = Checks::default();
    let mut valid = Vec::with_capacity(inputs.len());
    for (idx, input) in inputs.iter().enumerate() {
        let line_no = idx + 1;
        let item_ref = checks
            .line(line_no, text("item_ref", &input.item_ref, 100, true))
            .unwrap_or_default();
        let description = checks.line(line_no, text("description", &input.description, 500, false));
        let unit = checks
            .line(line_no, text("unit", &input.unit, 32, true))
            .unwrap_or_default();
        let ordered_quantity = checks.line(
            line_no,
            positive_quantity("ordered_quantity", &input.ordered_quantity),
        );
        valid.push(ValidOrderLine {
            line_number: i32::try_from(line_no).unwrap_or(i32::MAX),
            item_ref,
            description,
            unit,
            ordered_quantity,
        });
    }
    checks.finish()?;
    Ok(valid)
}

pub(crate) struct LotAllocationTarget<'a> {
    pub id: i64,
    pub line_number: i32,
    pub item_ref: &'a str,
    pub unit: &'a str,
    pub remaining: Decimal,
}

pub(crate) struct LotAllocationInput<'a> {
    pub target_id: i64,
    pub lot_code: &'a str,
    pub quantity: &'a str,
}

pub(crate) struct ValidLotAllocation {
    pub line_number: i32,
    pub target_id: i64,
    pub item_ref: String,
    pub unit: String,
    pub lot_code: Option<String>,
    pub quantity: Decimal,
}

/// Shared lot-allocation validator reused by transfer-order shipping and
/// outbound picking confirmation: validates target line membership, optional
/// lot code (1..=255 chars, no control chars), positive quantity (<= 4 dp),
/// and ensures cumulative quantity per target line does not exceed remaining.
pub(crate) fn validate_lot_allocations<F>(
    targets: &[LotAllocationTarget<'_>],
    inputs: &[LotAllocationInput<'_>],
    id_field: &'static str,
    missing_message: &'static str,
    over_allocated: F,
) -> std::result::Result<Vec<ValidLotAllocation>, Refusal>
where
    F: Fn(i32, Decimal) -> Refusal,
{
    if inputs.is_empty() {
        return Err(Refusal::NoLines);
    }
    let by_id: HashMap<i64, &LotAllocationTarget<'_>> =
        targets.iter().map(|target| (target.id, target)).collect();
    let mut checks = Checks::default();
    let mut totals_by_line: BTreeMap<i64, Decimal> = BTreeMap::new();
    let mut valid = Vec::with_capacity(inputs.len());
    for (idx, input) in inputs.iter().enumerate() {
        let line_no = idx + 1;
        let Some(target) = by_id.get(&input.target_id).copied() else {
            checks.line::<()>(line_no, Err(FieldError::new(id_field, missing_message)));
            continue;
        };
        let lot_code = checks.line(line_no, text("lot_code", input.lot_code, 255, false));
        let quantity = checks.line(line_no, positive_quantity("quantity", input.quantity));
        if quantity > Decimal::ZERO {
            *totals_by_line.entry(target.id).or_default() += quantity;
        }
        valid.push(ValidLotAllocation {
            line_number: i32::try_from(line_no).unwrap_or(i32::MAX),
            target_id: target.id,
            item_ref: target.item_ref.to_owned(),
            unit: target.unit.to_owned(),
            lot_code,
            quantity,
        });
    }
    checks.finish()?;
    for (line_id, allocated) in totals_by_line {
        let target = by_id[&line_id];
        if allocated > target.remaining {
            return Err(over_allocated(target.line_number, target.remaining));
        }
    }
    Ok(valid)
}

pub(crate) struct ValidShipmentLine {
    pub line_number: i32,
    pub transfer_order_line_id: i64,
    pub item_ref: String,
    pub unit: String,
    pub lot_code: Option<String>,
    pub quantity: Decimal,
}

pub(crate) fn shipment_lines(
    order: &TransferOrder,
    inputs: &[NewShipmentLine],
) -> std::result::Result<Vec<ValidShipmentLine>, Refusal> {
    let targets: Vec<LotAllocationTarget<'_>> = order
        .lines
        .iter()
        .map(|line| LotAllocationTarget {
            id: line.id,
            line_number: line.line_number,
            item_ref: &line.item_ref,
            unit: &line.unit,
            remaining: line.unshipped_quantity(),
        })
        .collect();
    let alloc_inputs: Vec<LotAllocationInput<'_>> = inputs
        .iter()
        .map(|input| LotAllocationInput {
            target_id: input.transfer_order_line_id,
            lot_code: &input.lot_code,
            quantity: &input.quantity,
        })
        .collect();
    let valid = validate_lot_allocations(
        &targets,
        &alloc_inputs,
        "transfer_order_line_id",
        "is not a line on this transfer order",
        |line_number, remaining| Refusal::OverShipped {
            line_number,
            remaining,
        },
    )?;
    Ok(valid
        .into_iter()
        .map(|row| ValidShipmentLine {
            line_number: row.line_number,
            transfer_order_line_id: row.target_id,
            item_ref: row.item_ref,
            unit: row.unit,
            lot_code: row.lot_code,
            quantity: row.quantity,
        })
        .collect())
}

pub(crate) struct ValidReceiptLine {
    pub line_number: i32,
    pub transfer_order_line_id: i64,
    pub shipment_id: i64,
    pub shipment_line_id: i64,
    pub item_ref: String,
    pub unit: String,
    pub lot_code: Option<String>,
    pub quantity: Decimal,
}

pub(crate) fn receipt_lines(
    order: &TransferOrder,
    inputs: &[NewReceiptLine],
) -> std::result::Result<Vec<ValidReceiptLine>, Refusal> {
    if inputs.is_empty() {
        return Err(Refusal::NoLines);
    }
    let mut shipment_lines_by_id = HashMap::new();
    for shipment in &order.shipments {
        for sline in &shipment.lines {
            shipment_lines_by_id.insert(sline.id, (shipment.id, sline));
        }
    }
    let mut checks = Checks::default();
    let mut totals_by_sline: BTreeMap<i64, Decimal> = BTreeMap::new();
    let mut valid = Vec::with_capacity(inputs.len());
    for (idx, input) in inputs.iter().enumerate() {
        let line_no = idx + 1;
        let Some(&(shipment_id, sline)) = shipment_lines_by_id.get(&input.shipment_line_id) else {
            checks.line::<()>(
                line_no,
                Err(FieldError::new(
                    "shipment_line_id",
                    "is not a shipped line on this transfer order",
                )),
            );
            continue;
        };
        let quantity = checks.line(line_no, positive_quantity("quantity", &input.quantity));
        if quantity > Decimal::ZERO {
            *totals_by_sline.entry(sline.id).or_default() += quantity;
        }
        valid.push(ValidReceiptLine {
            line_number: i32::try_from(line_no).unwrap_or(i32::MAX),
            transfer_order_line_id: sline.transfer_order_line_id,
            shipment_id,
            shipment_line_id: sline.id,
            item_ref: sline.item_ref.clone(),
            unit: sline.unit.clone(),
            lot_code: sline.lot_code.clone(),
            quantity,
        });
    }
    checks.finish()?;
    for (sline_id, receiving) in totals_by_sline {
        let (_, sline) = shipment_lines_by_id[&sline_id];
        let remaining = sline.in_transit_quantity();
        if receiving > remaining {
            return Err(Refusal::OverReceived {
                shipment_line_id: sline_id,
                remaining,
            });
        }
    }
    Ok(valid)
}

/// Both the facade and the web contract use these form labels. Unknown keys
/// can come from the contract and must not appear in the message.
pub(crate) fn field_message(field: &str, line: Option<usize>, message: &str) -> String {
    let label = match field {
        "bin_code" => "Bin",
        "carrier_reference" => "Carrier reference",
        "company_id" => "Company",
        "customer_code" => "Customer code",
        "customer_kind" => "Customer type",
        "default_picking_location_code" => "Default picking location",
        "description" => "Description",
        "destination_location_code" => "Destination location",
        "dimension_unit" => "Dimension unit",
        "expected_receive_on" => "Expected receive date",
        "expected_ship_on" => "Expected ship date",
        "gross_weight" => "Gross weight",
        "height" => "Height",
        "in_transit_location_code" => "In-transit location",
        "item_ref" => "Item reference",
        "length" => "Length",
        "lines" => "Lines",
        "lot_code" => "Lot code",
        "net_weight" => "Net weight",
        "notes" => "Notes",
        "ordered_quantity" => "Quantity",
        "package_type" => "Package type",
        "pick_sequence" => "Pick sequence",
        "picking_allocation_id" => "Picked lot",
        "picking_list_id" => "Picking list",
        "picking_list_line_id" => "Picking list line",
        "quantity" => "Quantity",
        "reason" => "Reason",
        "received_on" => "Receive date",
        "reference" => "Reference",
        "requested_quantity" => "Quantity",
        "sales_order_number" => "Sales order ref",
        "shipment_line_id" => "Shipment line",
        "shipped_on" => "Ship date",
        "short_quantity" => "Short quantity",
        "source_location_code" => "Source location",
        "source_order_line_number" => "Sales order line",
        "transfer_order_id" => "Transfer order",
        "transfer_order_line_id" => "Transfer order line",
        "unit" => "Unit",
        "warehouse_location_code" => "Warehouse location",
        "weight_unit" => "Weight unit",
        "width" => "Width",
        _ => "Value",
    };
    let text = if message.ends_with(['.', '!', '?']) {
        format!("{label}: {message}")
    } else {
        format!("{label} {message}.")
    };
    match line {
        Some(number) => format!("Line {number}: {text}"),
        None => text,
    }
}
