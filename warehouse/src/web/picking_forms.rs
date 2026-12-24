//! Form models and JSON builders for picking list and packing list modals.
use crate::{PickingAllocation, PickingList};
use bilibi_database::{Error, Result};
use bilibi_ui::{params, Choice, Field, InputKind};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(super) struct DraftPickLine {
    pub source_order_line_number: Option<i32>,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: String,
    pub unit: String,
    pub bin_code: String,
    pub pick_sequence: String,
    pub quantity: String,
}

pub(super) struct DraftPickLineRow {
    pub index: usize,
    pub item_ref: Field,
    pub description: Field,
    pub unit: Field,
    pub bin_code: Field,
    pub pick_sequence: Field,
    pub quantity: Field,
}

pub(super) fn build_picking_header_fields(
    form_name: &str,
    prefix: &str,
    values: &HashMap<String, String>,
    include_order_fields: bool,
) -> (Vec<Field>, Field) {
    let val = |k: &str| values.get(k).cloned().unwrap_or_default();
    let mut fields = vec![Field::in_form(form_name, "warehouse_location_code")
        .id(format!("{prefix}-warehouse-location"))
        .label("Warehouse location")
        .value(val("warehouse_location_code"))
        .required()
        .placeholder("MAIN-WH")];
    if include_order_fields {
        fields.push(
            Field::in_form(form_name, "sales_order_number")
                .id(format!("{prefix}-sales-order-number"))
                .label("Sales order ref")
                .value(val("sales_order_number"))
                .placeholder("SO-1001"),
        );
        fields.push(
            Field::in_form(form_name, "customer_code")
                .id(format!("{prefix}-customer-code"))
                .label("Customer code")
                .value(val("customer_code"))
                .placeholder("CUST-01"),
        );
    }
    fields.push(
        Field::in_form(form_name, "reference")
            .id(format!("{prefix}-reference"))
            .label("Reference")
            .value(val("reference")),
    );
    let notes = Field::in_form(form_name, "notes")
        .id(format!("{prefix}-notes"))
        .label("Notes")
        .kind(InputKind::Textarea)
        .attr("maxlength", "1000")
        .value(val("notes"));
    (fields, notes)
}

pub(super) fn build_pick_line_rows(
    form_name: &str,
    prefix: &str,
    lines: &[DraftPickLine],
) -> Vec<DraftPickLineRow> {
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| DraftPickLineRow {
            index: i,
            item_ref: Field::in_form(form_name, &format!("line_{i}_item_ref"))
                .id(format!("{prefix}-item-{i}"))
                .label("Item reference")
                .value(&line.item_ref)
                .required()
                .placeholder("SKU-001")
                .wrapper_class("mb-0"),
            description: Field::in_form(form_name, &format!("line_{i}_description"))
                .id(format!("{prefix}-desc-{i}"))
                .label("Description")
                .value(&line.description)
                .wrapper_class("mb-0"),
            unit: Field::in_form(form_name, &format!("line_{i}_unit"))
                .id(format!("{prefix}-unit-{i}"))
                .label("Unit")
                .value(&line.unit)
                .required()
                .placeholder("pcs")
                .wrapper_class("mb-0"),
            bin_code: Field::in_form(form_name, &format!("line_{i}_bin_code"))
                .id(format!("{prefix}-bin-{i}"))
                .label("Bin")
                .value(&line.bin_code)
                .placeholder("A-01")
                .wrapper_class("mb-0"),
            pick_sequence: Field::in_form(form_name, &format!("line_{i}_pick_sequence"))
                .id(format!("{prefix}-seq-{i}"))
                .label("Seq")
                .value(&line.pick_sequence)
                .placeholder("1")
                .wrapper_class("mb-0"),
            quantity: Field::in_form(form_name, &format!("line_{i}_quantity"))
                .id(format!("{prefix}-qty-{i}"))
                .label("Qty")
                .value(&line.quantity)
                .required()
                .placeholder("10")
                .wrapper_class("mb-0"),
        })
        .collect()
}

pub(super) fn read_picking_draft_form(
    payload: &Value,
    form_name: &str,
    header: &mut HashMap<String, String>,
    lines: &mut [DraftPickLine],
    selected_company: Option<&mut Option<i64>>,
) -> Result<()> {
    let values = params::form_values_checked(payload, form_name, params::FIELD_LIMIT)
        .map_err(Error::refused)?;
    if let Some(slot) = selected_company {
        if let Some(id) = values
            .get("company_id")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0)
        {
            *slot = Some(id);
        }
    }
    for key in [
        "warehouse_location_code",
        "sales_order_number",
        "customer_code",
        "reference",
        "notes",
    ] {
        if let Some(v) = values.get(key) {
            header.insert(key.into(), v.clone());
        }
    }
    for (i, line) in lines.iter_mut().enumerate() {
        if let Some(v) = values.get(&format!("line_{i}_item_ref")) {
            line.item_ref = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_description")) {
            line.description = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_unit")) {
            line.unit = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_bin_code")) {
            line.bin_code = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_pick_sequence")) {
            line.pick_sequence = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_quantity")) {
            line.quantity = v.clone();
        }
    }
    Ok(())
}

pub(super) fn picking_lines_json(lines: &[DraftPickLine]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| {
            let mut obj = serde_json::Map::new();
            if let Some(sol) = line.source_order_line_number {
                obj.insert("source_order_line_number".into(), json!(sol));
            }
            if let Some(pid) = line.product_id {
                obj.insert("product_id".into(), json!(pid));
            }
            obj.insert("item_ref".into(), json!(line.item_ref));
            obj.insert("description".into(), json!(line.description));
            obj.insert("unit".into(), json!(line.unit));
            obj.insert("bin_code".into(), json!(line.bin_code));
            let seq_raw = line.pick_sequence.trim();
            if !seq_raw.is_empty() {
                if let Ok(seq) = seq_raw.parse::<i64>() {
                    obj.insert("pick_sequence".into(), json!(seq));
                } else {
                    obj.insert("pick_sequence".into(), json!(seq_raw));
                }
            }
            obj.insert("requested_quantity".into(), json!(line.quantity));
            Value::Object(obj)
        })
        .collect()
}

// --- Confirm pick modal ---

#[derive(Clone, Default)]
pub(super) struct DraftConfirmPickRow {
    pub line_id: String,
    pub lot_code: String,
    pub quantity: String,
    pub short_quantity: String,
    pub short_reason: String,
}

pub(super) struct ConfirmPickRowView {
    pub index: usize,
    pub pick_line: Field,
    pub remaining: String,
    pub lot_code: Field,
    pub quantity: Field,
    pub short_quantity: Field,
    pub short_reason: Field,
}

pub(super) fn build_confirm_pick_rows(
    list: &PickingList,
    rows: &[DraftConfirmPickRow],
) -> Vec<ConfirmPickRowView> {
    let choices: Vec<Choice> = list
        .lines
        .iter()
        .filter(|l| l.remaining_quantity() > rust_decimal::Decimal::ZERO)
        .map(|l| {
            let bin = l
                .bin_code
                .as_deref()
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            Choice::new(
                format!("#{} {}{} ({})", l.pick_sequence, l.item_ref, bin, l.unit),
                l.id.to_string(),
            )
        })
        .collect();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let remaining = row
                .line_id
                .parse::<i64>()
                .ok()
                .and_then(|id| list.lines.iter().find(|l| l.id == id))
                .map(|l| format!("{} {}", l.remaining_quantity(), l.unit))
                .unwrap_or_else(|| "—".into());
            ConfirmPickRowView {
                index: i,
                pick_line: Field::in_form("pick", &format!("pick_{i}_line_id"))
                    .id(format!("pick-row-line-{i}"))
                    .label("Pick line")
                    .kind(InputKind::Select)
                    .options(choices.clone())
                    .value(&row.line_id)
                    .wrapper_class("mb-0"),
                remaining,
                lot_code: Field::in_form("pick", &format!("pick_{i}_lot_code"))
                    .id(format!("pick-row-lot-{i}"))
                    .label("Lot code")
                    .value(&row.lot_code)
                    .placeholder("LOT-01")
                    .wrapper_class("mb-0"),
                quantity: Field::in_form("pick", &format!("pick_{i}_quantity"))
                    .id(format!("pick-row-qty-{i}"))
                    .label("Picked qty")
                    .value(&row.quantity)
                    .placeholder("0")
                    .wrapper_class("mb-0"),
                short_quantity: Field::in_form("pick", &format!("pick_{i}_short_quantity"))
                    .id(format!("pick-row-short-{i}"))
                    .label("Short qty")
                    .value(&row.short_quantity)
                    .placeholder("0")
                    .wrapper_class("mb-0"),
                short_reason: Field::in_form("pick", &format!("pick_{i}_short_reason"))
                    .id(format!("pick-row-reason-{i}"))
                    .label("Short reason")
                    .attr("maxlength", "500")
                    .value(&row.short_reason)
                    .placeholder("Out of stock")
                    .wrapper_class("mb-0"),
            }
        })
        .collect()
}

pub(super) fn read_confirm_pick_form(
    payload: &Value,
    rows: &mut [DraftConfirmPickRow],
) -> Result<()> {
    let values = params::form_values_checked(payload, "pick", params::FIELD_LIMIT)
        .map_err(Error::refused)?;
    for (i, row) in rows.iter_mut().enumerate() {
        if let Some(v) = values.get(&format!("pick_{i}_line_id")) {
            row.line_id = v.clone();
        }
        if let Some(v) = values.get(&format!("pick_{i}_lot_code")) {
            row.lot_code = v.clone();
        }
        if let Some(v) = values.get(&format!("pick_{i}_quantity")) {
            row.quantity = v.clone();
        }
        if let Some(v) = values.get(&format!("pick_{i}_short_quantity")) {
            row.short_quantity = v.clone();
        }
        if let Some(v) = values.get(&format!("pick_{i}_short_reason")) {
            row.short_reason = v.clone();
        }
    }
    Ok(())
}

pub(super) fn confirm_pick_payload(
    company_id: i64,
    id: i64,
    revision: i32,
    rows: &[DraftConfirmPickRow],
) -> Value {
    let mut allocations = Vec::new();
    let mut short_picks = Vec::new();
    for row in rows {
        let line_id = row.line_id.parse::<i64>().unwrap_or(0);
        if !row.quantity.trim().is_empty() {
            allocations.push(json!({
                "picking_list_line_id": line_id,
                "lot_code": row.lot_code,
                "quantity": row.quantity,
            }));
        }
        if !row.short_quantity.trim().is_empty() {
            short_picks.push(json!({
                "picking_list_line_id": line_id,
                "short_quantity": row.short_quantity,
                "reason": row.short_reason,
            }));
        }
    }
    json!({
        "company_id": company_id,
        "id": id,
        "expected_revision": revision,
        "allocations": allocations,
        "short_picks": short_picks,
    })
}

// --- Create packing list modal ---

#[derive(Clone, Default)]
pub(super) struct DraftPackRow {
    pub package_type: String,
    pub allocation_id: String,
    pub quantity: String,
    pub gross_weight: String,
    pub net_weight: String,
    pub weight_unit: String,
    pub length: String,
    pub width: String,
    pub height: String,
    pub dimension_unit: String,
}

pub(super) struct PackRowView {
    pub index: usize,
    pub package_type: Field,
    pub allocation: Field,
    pub quantity: Field,
    pub gross_weight: Field,
    pub net_weight: Field,
    pub weight_unit: Field,
    pub length: Field,
    pub width: Field,
    pub height: Field,
    pub dimension_unit: Field,
}

pub(super) fn build_pack_rows(
    allocs: &[PickingAllocation],
    rows: &[DraftPackRow],
) -> Vec<PackRowView> {
    let choices: Vec<Choice> = allocs
        .iter()
        .filter(|a| a.unpacked_quantity() > rust_decimal::Decimal::ZERO)
        .map(|a| {
            let lot = a
                .lot_code
                .as_deref()
                .map(|l| format!(" / {l}"))
                .unwrap_or_default();
            Choice::new(
                format!(
                    "{}{} ({} {} left)",
                    a.item_ref,
                    lot,
                    a.unpacked_quantity(),
                    a.unit
                ),
                a.id.to_string(),
            )
        })
        .collect();
    rows.iter()
        .enumerate()
        .map(|(i, row)| PackRowView {
            index: i,
            package_type: Field::in_form("pack", &format!("pack_{i}_type"))
                .id(format!("pack-type-{i}"))
                .label("Type")
                .value(&row.package_type)
                .required()
                .placeholder("Carton")
                .wrapper_class("mb-0"),
            allocation: Field::in_form("pack", &format!("pack_{i}_alloc"))
                .id(format!("pack-alloc-{i}"))
                .label("Allocation")
                .kind(InputKind::Select)
                .options(choices.clone())
                .value(&row.allocation_id)
                .wrapper_class("mb-0"),
            quantity: Field::in_form("pack", &format!("pack_{i}_qty"))
                .id(format!("pack-qty-{i}"))
                .label("Qty")
                .value(&row.quantity)
                .required()
                .wrapper_class("mb-0"),
            gross_weight: Field::in_form("pack", &format!("pack_{i}_gross"))
                .id(format!("pack-gross-{i}"))
                .label("Gross")
                .value(&row.gross_weight)
                .placeholder("12.5")
                .wrapper_class("mb-0"),
            net_weight: Field::in_form("pack", &format!("pack_{i}_net"))
                .id(format!("pack-net-{i}"))
                .label("Net")
                .value(&row.net_weight)
                .placeholder("11.8")
                .wrapper_class("mb-0"),
            weight_unit: Field::in_form("pack", &format!("pack_{i}_wtunit"))
                .id(format!("pack-wtunit-{i}"))
                .label("Wt unit")
                .value(&row.weight_unit)
                .placeholder("kg")
                .wrapper_class("mb-0"),
            length: Field::in_form("pack", &format!("pack_{i}_len"))
                .id(format!("pack-len-{i}"))
                .label("L")
                .value(&row.length)
                .placeholder("40")
                .wrapper_class("mb-0"),
            width: Field::in_form("pack", &format!("pack_{i}_wid"))
                .id(format!("pack-wid-{i}"))
                .label("W")
                .value(&row.width)
                .placeholder("30")
                .wrapper_class("mb-0"),
            height: Field::in_form("pack", &format!("pack_{i}_hgt"))
                .id(format!("pack-hgt-{i}"))
                .label("H")
                .value(&row.height)
                .placeholder("25")
                .wrapper_class("mb-0"),
            dimension_unit: Field::in_form("pack", &format!("pack_{i}_dimunit"))
                .id(format!("pack-dimunit-{i}"))
                .label("Dim unit")
                .value(&row.dimension_unit)
                .placeholder("cm")
                .wrapper_class("mb-0"),
        })
        .collect()
}

pub(super) fn read_pack_form(
    payload: &Value,
    header: &mut HashMap<String, String>,
    rows: &mut [DraftPackRow],
) -> Result<()> {
    let values = params::form_values_checked(payload, "pack", params::FIELD_LIMIT)
        .map_err(Error::refused)?;
    for key in ["ship_to", "reference", "notes"] {
        if let Some(v) = values.get(key) {
            header.insert(key.into(), v.clone());
        }
    }
    for (i, row) in rows.iter_mut().enumerate() {
        if let Some(v) = values.get(&format!("pack_{i}_type")) {
            row.package_type = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_alloc")) {
            row.allocation_id = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_qty")) {
            row.quantity = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_gross")) {
            row.gross_weight = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_net")) {
            row.net_weight = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_wtunit")) {
            row.weight_unit = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_len")) {
            row.length = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_wid")) {
            row.width = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_hgt")) {
            row.height = v.clone();
        }
        if let Some(v) = values.get(&format!("pack_{i}_dimunit")) {
            row.dimension_unit = v.clone();
        }
    }
    Ok(())
}

pub(super) fn create_packing_payload(
    company_id: i64,
    picking_list_id: i64,
    header: &HashMap<String, String>,
    rows: &[DraftPackRow],
) -> Value {
    let packages: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "package_type": row.package_type,
                "gross_weight": row.gross_weight,
                "net_weight": row.net_weight,
                "weight_unit": row.weight_unit,
                "length": row.length,
                "width": row.width,
                "height": row.height,
                "dimension_unit": row.dimension_unit,
                "lines": [{
                    "picking_allocation_id": row.allocation_id.parse::<i64>().unwrap_or(0),
                    "quantity": row.quantity,
                }]
            })
        })
        .collect();
    json!({
        "company_id": company_id,
        "picking_list_id": picking_list_id,
        "ship_to": header.get("ship_to").cloned().unwrap_or_default(),
        "reference": header.get("reference").cloned().unwrap_or_default(),
        "notes": header.get("notes").cloned().unwrap_or_default(),
        "packages": packages,
    })
}

pub(super) fn draft_edit_lines(list: &PickingList) -> Vec<DraftPickLine> {
    list.lines
        .iter()
        .map(|l| DraftPickLine {
            source_order_line_number: l.source_order_line_number,
            product_id: l.product_id,
            item_ref: l.item_ref.clone(),
            description: l.description.clone().unwrap_or_default(),
            unit: l.unit.clone(),
            bin_code: l.bin_code.clone().unwrap_or_default(),
            pick_sequence: l.pick_sequence.to_string(),
            quantity: l.requested_quantity.to_string(),
        })
        .collect()
}

pub(super) fn initial_confirm_pick_rows(list: &PickingList) -> Vec<DraftConfirmPickRow> {
    let mut rows: Vec<DraftConfirmPickRow> = list
        .lines
        .iter()
        .filter(|l| l.remaining_quantity() > rust_decimal::Decimal::ZERO)
        .map(|l| DraftConfirmPickRow {
            line_id: l.id.to_string(),
            lot_code: String::new(),
            quantity: l.remaining_quantity().to_string(),
            short_quantity: String::new(),
            short_reason: String::new(),
        })
        .collect();
    if rows.is_empty() {
        rows.push(DraftConfirmPickRow::default());
    }
    rows
}

pub(super) fn initial_pack_rows(list: &PickingList) -> Vec<DraftPackRow> {
    let mut rows: Vec<DraftPackRow> = list
        .allocations
        .iter()
        .filter(|a| a.unpacked_quantity() > rust_decimal::Decimal::ZERO)
        .map(|a| DraftPackRow {
            package_type: "Carton".into(),
            allocation_id: a.id.to_string(),
            quantity: a.unpacked_quantity().to_string(),
            weight_unit: "kg".into(),
            dimension_unit: "cm".into(),
            ..Default::default()
        })
        .collect();
    if rows.is_empty() {
        rows.push(DraftPackRow {
            package_type: "Carton".into(),
            ..Default::default()
        });
    }
    rows
}

pub(super) fn build_packing_header_fields(
    form_name: &str,
    prefix: &str,
    values: &HashMap<String, String>,
) -> (Vec<Field>, Field) {
    let val = |k: &str| values.get(k).cloned().unwrap_or_default();
    let fields = vec![
        Field::in_form(form_name, "ship_to")
            .id(format!("{prefix}-ship-to"))
            .label("Ship-to address")
            .attr("maxlength", "500")
            .value(val("ship_to")),
        Field::in_form(form_name, "reference")
            .id(format!("{prefix}-reference"))
            .label("Reference")
            .value(val("reference")),
    ];
    let notes = Field::in_form(form_name, "notes")
        .id(format!("{prefix}-notes"))
        .label("Notes")
        .kind(InputKind::Textarea)
        .attr("maxlength", "1000")
        .value(val("notes"));
    (fields, notes)
}
