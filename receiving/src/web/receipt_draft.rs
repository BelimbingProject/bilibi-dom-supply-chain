//! Shared receipt fields. Only a new receipt starts with the balance due.
use super::{render, Flash};
use crate::{NewReceipt, NewReceiptLine, Receipt};
use askama::Template;
use bilibi_database::Result;
use bilibi_supply_chain_purchasing::{NoticeForReceipt, ReceiptSource};
use bilibi_ui::{params, Field, FlashMap, Html, InputKind};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

const LINE_FIELDS: [&str; 3] = ["received_quantity", "rejected_quantity", "rejection_reason"];

#[derive(Template)]
#[template(path = "receipt_draft.html")]
struct Form {
    submit_event: &'static str,
    editing: bool,
    received_on: Field,
    supplier_reference: Field,
    notes: Field,
    lines: Vec<LineRow>,
    files: Html,
}
struct LineRow {
    id: i64,
    heading_id: String,
    heading: String,
    ordered: String,
    received: String,
    outstanding: String,
    inputs: [Field; 3],
}

#[derive(Template)]
#[template(path = "receipt_edit.html")]
struct Modal<'a> {
    flash: FlashMap<'a>,
    title: String,
    editor: Html,
}

pub(super) struct Editing {
    order: ReceiptSource,
    pub(super) revision: String,
    pub(super) draft: ReceiptDraft,
}
impl Editing {
    pub(super) fn new(receipt: &Receipt, order: ReceiptSource) -> Self {
        Self {
            order,
            revision: crate::agent::revision(receipt),
            draft: ReceiptDraft::from_receipt(receipt),
        }
    }
    pub(super) fn render(&self, receipt: &Receipt, flash: &Flash) -> Result<Html> {
        render(&Modal {
            flash: flash.map(),
            title: format!("Edit goods receipt #{}", receipt.receipt_number),
            editor: self.draft.render(&self.order, &receipt.received_on, None)?,
        })
    }
}

#[derive(Default)]
pub(super) struct ReceiptDraft {
    form: HashMap<String, String>,
    rows: HashMap<i64, HashMap<String, String>>,
    // A receipt can carry a weight override for landed costs. It is not an editable field here.
    weights: HashMap<i64, String>,
}
impl ReceiptDraft {
    pub(super) fn fill_outstanding(&mut self, order: &ReceiptSource) {
        self.rows.clear();
        for line in &order.lines {
            let remaining = line.quantity - line.received_quantity;
            if remaining > rust_decimal::Decimal::ZERO {
                self.rows.entry(line.id).or_default().insert(
                    "received_quantity".into(),
                    remaining.normalize().to_string(),
                );
            }
        }
    }

    /// Starts from what the notice still has to come on each of the order's
    /// lines, and from its delivery order number.
    pub(super) fn fill_notice(&mut self, order: &ReceiptSource, notice: &NoticeForReceipt) {
        self.rows.clear();
        for line in &notice.lines {
            let to_come = line.to_come();
            if !to_come.is_zero() && order.lines.iter().any(|l| l.id == line.order_line_id) {
                let row = self.rows.entry(line.order_line_id).or_default();
                let sum = row
                    .get("received_quantity")
                    .and_then(|shown| shown.parse::<rust_decimal::Decimal>().ok())
                    .unwrap_or_default()
                    + to_come;
                row.insert("received_quantity".into(), sum.normalize().to_string());
            }
        }
        if let Some(number) = &notice.reference {
            self.form
                .insert("supplier_reference".into(), number.clone());
        }
    }

    fn from_receipt(receipt: &Receipt) -> Self {
        let mut draft = Self {
            form: HashMap::from([
                ("received_on".into(), receipt.received_on.clone()),
                (
                    "supplier_reference".into(),
                    receipt.supplier_reference.clone().unwrap_or_default(),
                ),
                ("notes".into(), receipt.notes.clone().unwrap_or_default()),
            ]),
            ..Self::default()
        };
        for line in &receipt.lines {
            let id = line.order_line_id;
            let row = draft.rows.entry(id).or_default();
            for (field, value) in [
                ("received_quantity", line.received_quantity),
                ("rejected_quantity", line.rejected_quantity),
            ] {
                if !value.is_zero() {
                    row.insert(field.into(), value.normalize().to_string());
                }
            }
            if let Some(reason) = &line.rejection_reason {
                row.insert("rejection_reason".into(), reason.clone());
            }
            if let Some(weight) = line.unit_weight {
                draft.weights.insert(id, weight.to_string());
            }
        }
        draft
    }
    pub(super) fn input(&self, order_id: i64) -> NewReceipt {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        NewReceipt {
            order_id,
            delivery_notice_id: None,
            received_on: Some(value("received_on")),
            supplier_reference: value("supplier_reference"),
            notes: value("notes"),
            lines: self.lines(),
        }
    }
    /// The header fields and the per-order-line rows the form posted
    /// (`receipt[...]`, `receipt[lines][<order_line_id>][...]`).
    pub(super) fn read_form(&mut self, payload: &Value) {
        self.form.clear();
        self.rows.clear();
        let entries = payload
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k, v.as_str()?)));
        for (key, value) in entries {
            let Some(inner) = key
                .strip_prefix("receipt[")
                .and_then(|k| k.strip_suffix(']'))
            else {
                continue;
            };
            if let Some(rest) = inner.strip_prefix("lines][") {
                if let Some((id, field)) = rest.split_once("][") {
                    if let (Some(id), true) =
                        (params::positive_id(Some(id)), LINE_FIELDS.contains(&field))
                    {
                        self.rows
                            .entry(id)
                            .or_default()
                            .insert(field.into(), value.into());
                    }
                }
            } else if ["received_on", "supplier_reference", "notes"].contains(&inner) {
                self.form.insert(inner.into(), value.into());
            }
        }
    }
    /// One line per posted row with an accepted or rejected quantity, in
    /// order-line order (Bilimbi `Forms.lines_from_params/1`).
    fn lines(&self) -> Vec<NewReceiptLine> {
        let rows: BTreeMap<_, _> = self.rows.iter().collect();
        rows.into_iter()
            .filter_map(|(id, row)| {
                let v = |field: &str| row.get(field).cloned().unwrap_or_default();
                let (received, rejected) = (v("received_quantity"), v("rejected_quantity"));
                (!received.trim().is_empty() || !rejected.trim().is_empty()).then(|| {
                    NewReceiptLine {
                        order_line_id: *id,
                        received_quantity: received,
                        rejected_quantity: rejected,
                        rejection_reason: v("rejection_reason"),
                        unit_weight: self.weights.get(id).cloned().unwrap_or_default(),
                    }
                })
            })
            .collect()
    }

    pub(super) fn render(
        &self,
        order: &ReceiptSource,
        today: &str,
        files: Option<Html>,
    ) -> Result<Html> {
        let value = |key: &str| self.form.get(key).cloned();
        let field = |name: &str, title: &str| {
            Field::in_form("receipt", name)
                .label(title)
                .value(value(name).unwrap_or_default())
        };
        let lines = order
            .lines
            .iter()
            .map(|line| {
                let row = self.rows.get(&line.id);
                LineRow {
                    id: line.id,
                    heading_id: format!("receipt-heading-{}", line.id),
                    heading: format!(
                        "{}. {}{}",
                        line.line_number,
                        line.description,
                        line.external_item_ref
                            .as_deref()
                            .map(|reference| format!(" · {reference}"))
                            .unwrap_or_default()
                    ),
                    ordered: format!("{} {}", bilibi_locale::quantity(line.quantity), line.unit),
                    received: bilibi_locale::quantity(line.received_quantity),
                    outstanding: bilibi_locale::quantity(
                        (line.quantity - line.received_quantity).max(rust_decimal::Decimal::ZERO),
                    ),
                    inputs: LINE_FIELDS.map(|name| {
                        let control = Field::named(format!("receipt[lines][{}][{name}]", line.id))
                            .id(format!("receipt_lines_{}_{name}", line.id))
                            .label(match name {
                                "received_quantity" => "Accepted",
                                "rejected_quantity" => "Rejected",
                                _ => "Rejection reason",
                            })
                            .aria_label(format!(
                                "Line {} {}",
                                line.line_number,
                                match name {
                                    "received_quantity" => "accepted quantity",
                                    "rejected_quantity" => "rejected quantity",
                                    _ => "rejection reason",
                                }
                            ))
                            .value(row.and_then(|r| r.get(name)).cloned().unwrap_or_default());
                        if name == "rejection_reason" {
                            control.attr("maxlength", "500")
                        } else if name == "rejected_quantity" {
                            control
                                .attr("inputmode", "decimal")
                                .hint("Give a reason for a rejected quantity.")
                        } else {
                            control.attr("inputmode", "decimal")
                        }
                    }),
                }
            })
            .collect();

        render(&Form {
            editing: files.is_none(),
            submit_event: if files.is_some() {
                "save_receipt"
            } else {
                "update_receipt"
            },
            received_on: field("received_on", "Received on")
                .required()
                .kind(InputKind::Date)
                .value(value("received_on").unwrap_or_else(|| today.to_owned())),
            supplier_reference: field("supplier_reference", "Delivery order number"),
            notes: field("notes", "Notes").kind(InputKind::Textarea),
            lines,

            files: files.unwrap_or(Html::EMPTY),
        })
    }
}
