//! Shared draft transfer order form fields and line rows used by Create and Edit.
use crate::{NewTransferOrder, NewTransferOrderLine};
use bilibi_database::{Error, Result};
use bilibi_ui::{params, Choice, Field, Html, InputKind};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(super) struct DraftLine {
    pub item_ref: String,
    pub description: String,
    pub unit: String,
    pub quantity: String,
}

pub(super) struct DraftLineRow {
    pub index: usize,
    pub item_ref: Field,
    pub description: Field,
    pub unit: Field,
    pub quantity: Field,
}

pub(super) fn read_draft_form(
    payload: &Value,
    form_name: &str,
    fields: &mut HashMap<String, String>,
    lines: &mut [DraftLine],
    selected_company: Option<&mut Option<i64>>,
    company_search: Option<&mut String>,
) -> Result<()> {
    let values = params::form_values_checked(payload, form_name, params::FIELD_LIMIT)
        .map_err(Error::refused)?;
    if let Some(company_slot) = selected_company {
        if let Some(id) = values
            .get("company_id")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0)
        {
            *company_slot = Some(id);
        }
    }
    if let Some(search_slot) = company_search {
        if let Some(search) = values.get("company_id_search") {
            *search_slot = search.clone();
        }
    }
    for key in [
        "source_location_code",
        "destination_location_code",
        "in_transit_location_code",
        "expected_ship_on",
        "expected_receive_on",
        "reference",
        "notes",
    ] {
        if let Some(val) = values.get(key) {
            fields.insert(key.to_owned(), val.clone());
        }
    }
    for (idx, line) in lines.iter_mut().enumerate() {
        let prefix = format!("line_{idx}_");
        if let Some(v) = values.get(&format!("{prefix}item_ref")) {
            line.item_ref = v.clone();
        }
        if let Some(v) = values.get(&format!("{prefix}description")) {
            line.description = v.clone();
        }
        if let Some(v) = values.get(&format!("{prefix}unit")) {
            line.unit = v.clone();
        }
        if let Some(v) = values.get(&format!("{prefix}ordered_quantity")) {
            line.quantity = v.clone();
        }
    }
    Ok(())
}

pub(super) fn build_header_fields(
    form_name: &str,
    prefix: &str,
    values: &HashMap<String, String>,
) -> (Vec<Field>, Field) {
    let val = |k: &str| values.get(k).cloned().unwrap_or_default();
    let fields = vec![
        Field::in_form(form_name, "source_location_code")
            .id(format!("{prefix}-source"))
            .label("Source location")
            .required()
            .value(val("source_location_code"))
            .placeholder("MAIN"),
        Field::in_form(form_name, "destination_location_code")
            .id(format!("{prefix}-destination"))
            .label("Destination location")
            .required()
            .value(val("destination_location_code"))
            .placeholder("SITE-B"),
        Field::in_form(form_name, "in_transit_location_code")
            .id(format!("{prefix}-in-transit"))
            .label("In-transit location override")
            .value(val("in_transit_location_code"))
            .hint("Leave blank to use the company default when shipping."),
        Field::in_form(form_name, "reference")
            .id(format!("{prefix}-reference"))
            .label("Reference")
            .value(val("reference")),
        Field::in_form(form_name, "expected_ship_on")
            .id(format!("{prefix}-expected-ship"))
            .label("Expected ship date")
            .kind(InputKind::Date)
            .value(val("expected_ship_on")),
        Field::in_form(form_name, "expected_receive_on")
            .id(format!("{prefix}-expected-receive"))
            .label("Expected receive date")
            .kind(InputKind::Date)
            .value(val("expected_receive_on")),
    ];
    let notes = Field::in_form(form_name, "notes")
        .id(format!("{prefix}-notes"))
        .label("Notes")
        .kind(InputKind::Textarea)
        .value(val("notes"));
    (fields, notes)
}

pub(super) fn build_line_rows(
    form_name: &str,
    prefix: &str,
    lines: &[DraftLine],
) -> Vec<DraftLineRow> {
    lines
        .iter()
        .enumerate()
        .map(|(idx, line)| DraftLineRow {
            index: idx,
            item_ref: Field::in_form(form_name, &format!("line_{idx}_item_ref"))
                .id(format!("{prefix}-line-{idx}-item"))
                .aria_label(format!("Line {} item reference", idx + 1))
                .required()
                .value(&line.item_ref)
                .wrapper_class("w-full"),
            description: Field::in_form(form_name, &format!("line_{idx}_description"))
                .id(format!("{prefix}-line-{idx}-desc"))
                .aria_label(format!("Line {} description", idx + 1))
                .value(&line.description)
                .wrapper_class("w-full"),
            unit: Field::in_form(form_name, &format!("line_{idx}_unit"))
                .id(format!("{prefix}-line-{idx}-unit"))
                .aria_label(format!("Line {} unit", idx + 1))
                .required()
                .value(&line.unit)
                .wrapper_class("w-24"),
            quantity: Field::in_form(form_name, &format!("line_{idx}_ordered_quantity"))
                .id(format!("{prefix}-line-{idx}-qty"))
                .aria_label(format!("Line {} quantity", idx + 1))
                .required()
                .attr("inputmode", "decimal")
                .value(&line.quantity)
                .wrapper_class("w-28"),
        })
        .collect()
}

pub(super) fn build_new_order(
    fields: &HashMap<String, String>,
    lines: &[DraftLine],
) -> NewTransferOrder {
    let get = |k: &str| fields.get(k).cloned().unwrap_or_default();
    let opt_date = |k: &str| {
        let v = get(k);
        if v.trim().is_empty() {
            None
        } else {
            Some(v)
        }
    };
    NewTransferOrder {
        source_location_code: get("source_location_code"),
        destination_location_code: get("destination_location_code"),
        in_transit_location_code: get("in_transit_location_code"),
        expected_ship_on: opt_date("expected_ship_on"),
        expected_receive_on: opt_date("expected_receive_on"),
        reference: get("reference"),
        notes: get("notes"),
        lines: lines
            .iter()
            .map(|l| NewTransferOrderLine {
                item_ref: l.item_ref.clone(),
                description: l.description.clone(),
                unit: l.unit.clone(),
                ordered_quantity: l.quantity.clone(),
            })
            .collect(),
    }
}

pub(super) fn company_select(
    form_name: &str,
    id: &str,
    writable: &[&super::CompanyName],
    selected: Option<i64>,
) -> Result<Html> {
    if writable.len() <= 1 {
        return Ok(Html::EMPTY);
    }
    super::render(
        &Field::in_form(form_name, "company_id")
            .id(id)
            .label("Company")
            .kind(InputKind::Select)
            .required()
            .value(selected.map(|v| v.to_string()).unwrap_or_default())
            .options(
                writable
                    .iter()
                    .map(|c| Choice::new(&c.name, c.id.to_string()))
                    .collect(),
            ),
    )
}
