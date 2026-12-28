//! Form models and JSON builders for picking list and packing list modals.
use crate::PickingList;
use bilibi_database::{Error, Result};
use bilibi_ui::{params, Field, InputKind};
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
            .kind(InputKind::Textarea)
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
