//! Form models and JSON builders for picking list and packing list modals.
use super::picking_choices::{
    code_control, decode_custom_code, CodeControlSpec, PickingChoiceCatalog,
};
use super::{render, text, Core};
use crate::{ConfirmedSalesOrder, PickingList};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, Field, Html, IconButton, InputKind};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(super) struct DraftPickLine {
    pub key: usize,
    pub source_order_line_number: Option<i32>,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: String,
    pub unit: String,
    pub bin_code: String,
    pub pick_sequence: String,
    pub quantity: String,
    pub auto_description: String,
    pub auto_unit: String,
}

pub(super) struct DraftPickLineRow {
    pub key: usize,
    pub fields: Vec<Html>,
    pub remove: Html,
}

#[derive(Default)]
pub(super) struct DraftPickingForm {
    pub fields: HashMap<String, String>,
    pub lines: Vec<DraftPickLine>,
    pub next_key: usize,
    pub choices: PickingChoiceCatalog,
}

impl DraftPickingForm {
    pub fn reset_new(&mut self, default_location: Option<String>) {
        self.fields.clear();
        if let Some(loc) = default_location {
            self.fields.insert("warehouse_location_code".into(), loc);
        }
        self.lines = vec![DraftPickLine::default()];
        self.next_key = 1;
        self.choices = PickingChoiceCatalog::default();
    }

    pub fn reset_from_list(&mut self, list: &PickingList) {
        self.fields.clear();
        self.fields.insert(
            "warehouse_location_code".into(),
            list.warehouse_location_code.clone(),
        );
        self.fields.insert(
            "reference".into(),
            list.reference.clone().unwrap_or_default(),
        );
        self.fields
            .insert("notes".into(), list.notes.clone().unwrap_or_default());
        let (lines, next_key) = draft_edit_lines(list);
        self.lines = lines;
        self.next_key = next_key;
        self.choices = PickingChoiceCatalog::default();
    }

    pub async fn ensure_choices(
        &mut self,
        core: &Core,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<()> {
        if self.choices.company_id != company_id {
            self.choices = PickingChoiceCatalog::load(core, db, scope, company_id).await?;
        }
        Ok(())
    }

    pub fn read(
        &mut self,
        payload: &Value,
        form_name: &str,
        selected_company: Option<&mut Option<i64>>,
        order: Option<&ConfirmedSalesOrder>,
    ) -> Result<()> {
        read_picking_draft_form(
            payload,
            form_name,
            &mut self.fields,
            &mut self.lines,
            selected_company,
            Some(&self.choices),
            order,
        )
    }

    pub fn add_line(&mut self) {
        self.lines.push(DraftPickLine {
            key: self.next_key,
            ..DraftPickLine::default()
        });
        self.next_key += 1;
    }

    pub fn remove_line(&mut self, payload: &Value) {
        let raw = text(payload, "index");
        let idx_str = if raw.is_empty() {
            text(payload, "value")
        } else {
            raw
        };
        if let Ok(idx) = idx_str.parse::<usize>() {
            if self.lines.len() > 1 && idx < self.lines.len() {
                self.lines.remove(idx);
            }
        }
    }

    pub fn get(&self, key: &str) -> String {
        self.fields.get(key).cloned().unwrap_or_default()
    }

    pub fn lines_json(&self) -> Vec<Value> {
        picking_lines_json(&self.lines)
    }

    pub fn render(
        &self,
        form_name: &str,
        prefix: &str,
        remove_event: &str,
        include_order_fields: bool,
        order: Option<&ConfirmedSalesOrder>,
    ) -> Result<(Vec<Html>, Field, Vec<DraftPickLineRow>)> {
        let (header, notes) = build_picking_header_fields(
            form_name,
            prefix,
            &self.fields,
            include_order_fields,
            &self.choices,
        )?;
        let warehouse_loc = self
            .fields
            .get("warehouse_location_code")
            .map_or("", String::as_str);
        let rows = build_pick_line_rows(
            form_name,
            prefix,
            remove_event,
            &self.lines,
            &self.choices,
            order,
            warehouse_loc,
        )?;
        Ok((header, notes, rows))
    }
}

pub(super) fn build_picking_header_fields(
    form_name: &str,
    prefix: &str,
    values: &HashMap<String, String>,
    include_order_fields: bool,
    choices: &PickingChoiceCatalog,
) -> Result<(Vec<Html>, Field)> {
    let val = |k: &str| values.get(k).cloned().unwrap_or_default();
    let warehouse_location = code_control(CodeControlSpec {
        id: &format!("{prefix}-warehouse-location"),
        form: form_name,
        name: "warehouse_location_code",
        label: "Warehouse location",
        value: &val("warehouse_location_code"),
        required: true,
        allow_custom: true,
        case_insensitive: true,
        custom_label: "Use location",
        options: &choices.locations,
        ..Default::default()
    })?;
    let mut fields = vec![warehouse_location];
    if include_order_fields {
        fields.push(render(
            &Field::in_form(form_name, "sales_order_number")
                .id(format!("{prefix}-sales-order-number"))
                .label("Sales order number")
                .value(val("sales_order_number")),
        )?);
        fields.push(render(
            &Field::in_form(form_name, "customer_code")
                .id(format!("{prefix}-customer-code"))
                .label("Customer code")
                .value(val("customer_code")),
        )?);
    }
    fields.push(render(
        &Field::in_form(form_name, "reference")
            .id(format!("{prefix}-reference"))
            .label("Reference")
            .value(val("reference")),
    )?);
    let notes = Field::in_form(form_name, "notes")
        .id(format!("{prefix}-notes"))
        .label("Notes")
        .kind(InputKind::Textarea)
        .attr("maxlength", "1000")
        .value(val("notes"));
    Ok((fields, notes))
}

pub(super) fn build_pick_line_rows(
    form_name: &str,
    prefix: &str,
    remove_event: &str,
    lines: &[DraftPickLine],
    choices: &PickingChoiceCatalog,
    order: Option<&ConfirmedSalesOrder>,
    warehouse_location: &str,
) -> Result<Vec<DraftPickLineRow>> {
    let item_options = choices.item_choices(order);
    let bin_options = choices.bin_choices(warehouse_location);
    let allow_custom_catalog = order.is_none();
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let unit_options = choices.unit_choices(order, &line.item_ref);
        let item_ref = code_control(CodeControlSpec {
            id: &format!("{prefix}-item-{i}"),
            form: form_name,
            name: &format!("line_{i}_item_ref"),
            label: "Item reference",
            value: &line.item_ref,
            required: true,
            allow_custom: allow_custom_catalog,
            custom_label: "Use item",
            options: &item_options,
            ..Default::default()
        })?;
        let description = render(
            &Field::in_form(form_name, &format!("line_{i}_description"))
                .id(format!("{prefix}-desc-{i}"))
                .label("Description")
                .value(&line.description),
        )?;
        let unit = code_control(CodeControlSpec {
            id: &format!("{prefix}-unit-{i}"),
            form: form_name,
            name: &format!("line_{i}_unit"),
            label: "Unit",
            value: &line.unit,
            required: true,
            allow_custom: allow_custom_catalog,
            custom_label: "Use unit",
            options: &unit_options,
            ..Default::default()
        })?;
        let bin_code = code_control(CodeControlSpec {
            id: &format!("{prefix}-bin-{i}"),
            form: form_name,
            name: &format!("line_{i}_bin_code"),
            label: "Bin",
            value: &line.bin_code,
            required: false,
            allow_custom: true,
            case_insensitive: true,
            custom_label: "Use bin",
            options: &bin_options,
            ..Default::default()
        })?;
        let pick_sequence = render(
            &Field::in_form(form_name, &format!("line_{i}_pick_sequence"))
                .id(format!("{prefix}-seq-{i}"))
                .label("Pick sequence")
                .value(&line.pick_sequence)
                .attr("inputmode", "numeric"),
        )?;
        let quantity = render(
            &Field::in_form(form_name, &format!("line_{i}_quantity"))
                .id(format!("{prefix}-qty-{i}"))
                .label("Quantity")
                .value(&line.quantity)
                .required()
                .attr("inputmode", "decimal"),
        )?;
        let remove = if lines.len() > 1 {
            render(&IconButton {
                id: &format!("remove-{prefix}-line-{}", line.key),
                event: remove_event,
                name: "index",
                value: &i.to_string(),
                aria_label: &format!("Remove line {}", i + 1),
                ..IconButton::delete("Remove line")
            })?
        } else {
            Html::EMPTY
        };
        out.push(DraftPickLineRow {
            key: line.key,
            fields: vec![
                item_ref,
                description,
                unit,
                bin_code,
                pick_sequence,
                quantity,
            ],
            remove,
        });
    }
    Ok(out)
}

pub(super) fn read_picking_draft_form(
    payload: &Value,
    form_name: &str,
    header: &mut HashMap<String, String>,
    lines: &mut [DraftPickLine],
    selected_company: Option<&mut Option<i64>>,
    choices: Option<&PickingChoiceCatalog>,
    order: Option<&ConfirmedSalesOrder>,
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
    if let Some(v) = values.get("warehouse_location_code") {
        header.insert("warehouse_location_code".into(), decode_custom_code(v));
    }
    for key in ["sales_order_number", "customer_code", "reference", "notes"] {
        if let Some(v) = values.get(key) {
            header.insert(key.into(), v.clone());
        }
    }
    for (i, line) in lines.iter_mut().enumerate() {
        let prev_item = line.item_ref.clone();
        let prev_unit = line.unit.clone();
        if let Some(v) = values.get(&format!("line_{i}_item_ref")) {
            line.item_ref = decode_custom_code(v);
        }
        if let Some(v) = values.get(&format!("line_{i}_description")) {
            line.description = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_unit")) {
            line.unit = decode_custom_code(v);
        }
        if let Some(v) = values.get(&format!("line_{i}_bin_code")) {
            line.bin_code = decode_custom_code(v);
        }
        if let Some(v) = values.get(&format!("line_{i}_pick_sequence")) {
            line.pick_sequence = v.clone();
        }
        if let Some(v) = values.get(&format!("line_{i}_quantity")) {
            line.quantity = v.clone();
        }
        let item_changed = !line.item_ref.trim().eq_ignore_ascii_case(prev_item.trim());
        let unit_changed = !line.unit.trim().eq_ignore_ascii_case(prev_unit.trim());
        if item_changed {
            line.source_order_line_number = None;
            line.product_id = None;
            let prev_info = choices.and_then(|c| c.item_info(&prev_item, order));
            let info = choices.and_then(|c| c.item_info(&line.item_ref, order));
            let was_auto_desc = (!line.auto_description.is_empty()
                && line.description == line.auto_description)
                || prev_info
                    .as_ref()
                    .is_some_and(|p| !p.name.is_empty() && line.description == p.name);
            let was_auto_unit = (!line.auto_unit.is_empty()
                && line.unit.eq_ignore_ascii_case(&line.auto_unit))
                || prev_info
                    .as_ref()
                    .is_some_and(|p| !p.unit.is_empty() && line.unit.eq_ignore_ascii_case(&p.unit));
            let new_name = info.as_ref().map_or("", |i| i.name.as_str());
            let new_unit = info.as_ref().map_or("", |i| i.unit.as_str());
            if line.description.trim().is_empty() || was_auto_desc {
                if !new_name.is_empty() {
                    line.description = new_name.to_owned();
                    line.auto_description = new_name.to_owned();
                } else {
                    if was_auto_desc {
                        line.description.clear();
                    }
                    line.auto_description.clear();
                }
            } else {
                line.auto_description.clear();
            }
            if line.unit.trim().is_empty() || was_auto_unit {
                if !new_unit.is_empty() {
                    line.unit = new_unit.to_owned();
                    line.auto_unit = new_unit.to_owned();
                } else {
                    if was_auto_unit {
                        line.unit.clear();
                    }
                    line.auto_unit.clear();
                }
            } else {
                line.auto_unit.clear();
            }
        } else if unit_changed {
            line.source_order_line_number = None;
            if order.is_some() {
                line.product_id = None;
            }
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

pub(super) fn draft_edit_lines(list: &PickingList) -> (Vec<DraftPickLine>, usize) {
    let lines: Vec<DraftPickLine> = list
        .lines
        .iter()
        .enumerate()
        .map(|(idx, l)| DraftPickLine {
            key: idx,
            source_order_line_number: l.source_order_line_number,
            product_id: l.product_id,
            item_ref: l.item_ref.clone(),
            description: l.description.clone().unwrap_or_default(),
            unit: l.unit.clone(),
            bin_code: l.bin_code.clone().unwrap_or_default(),
            pick_sequence: l.pick_sequence.to_string(),
            quantity: l.requested_quantity.to_string(),
            auto_description: String::new(),
            auto_unit: String::new(),
        })
        .collect();
    let next_key = lines.len();
    (lines, next_key)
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
