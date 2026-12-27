//! The draft purchase order's line editor: the rows drawn from the server-kept
//! draft (`line_draft.rs`), and the Remove and Paste events that change it.
use super::super::line_draft::{self, MAX_LINES};
use super::Orders;
use bilibi_database::Result;
use bilibi_ui::{Choice, Field, Html, IconButton, InputKind};
use std::collections::BTreeMap;

/// One row of the draft's lines: its stable identity, its inputs and the
/// button that removes it (none while it is the only row).
pub(super) struct DraftLine {
    pub(super) row: u32,
    pub(super) heading: String,
    pub(super) fields: [Field; 6],
    pub(super) remove: Html,
}
/// The inputs of a line, in the order of the dialog and of a pasted row.
pub(super) const LINE_FIELDS: [&str; 6] = [
    "description",
    "external_item_ref",
    "quantity",
    "unit",
    "unit_price",
    "tax_code_id",
];
pub(super) fn line_name(row: u32, field: &str) -> String {
    line_draft::name("order", row, field)
}
pub(super) fn too_many_lines() -> String {
    // TODO(copy): no existing sentence for a draft that holds the most lines.
    format!(
        "A purchase order holds at most {} lines here. Save this one as a draft and raise another for the rest.",
        MAX_LINES
    )
}

/// The sentence for a refused save. The operation numbers a line's errors from
/// its own list; with many lines a person needs the number the dialog shows, so
/// each line error names its line. Anything else keeps the operation's sentence.
pub(super) fn refusal_text(fields: &BTreeMap<String, Vec<String>>) -> String {
    let mut numbered: Vec<(usize, String)> = Vec::new();
    for (field, messages) in fields {
        let Some((index, name)) = field
            .strip_prefix("lines.")
            .and_then(|rest| rest.split_once('.'))
            .and_then(|(index, name)| Some((index.parse::<usize>().ok()?, name)))
        else {
            continue;
        };
        for message in messages {
            let label = format!("Line {} {}", index + 1, name.replace('_', " "));
            numbered.push((
                index,
                if message.ends_with(['.', '!', '?']) {
                    format!("{label}: {message}")
                } else {
                    format!("{label} {message}.")
                },
            ));
        }
    }
    if numbered.is_empty() {
        return fields.get("record").map_or_else(
            || "Check the values entered.".to_owned(),
            |messages| messages.join(" "),
        );
    }
    numbered.sort_by_key(|(index, _)| *index);
    numbered
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Orders {
    /// The inputs of every row, with each price hint taken from the supplier's
    /// agreements for that row's item and quantity.
    pub(super) fn draft_lines(
        &self,
        item_ref_suggestions: &[String],
        currency: &str,
        today: &str,
        has_supplier: bool,
    ) -> Result<Vec<DraftLine>> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let crowded = self.draft.rows().len() > 1;
        self.draft
            .rows()
            .iter()
            .enumerate()
            .map(|(position, &row)| {
                let item_ref = value(&line_name(row, "external_item_ref"));
                let qty = value(&line_name(row, "quantity"));
                let (price_placeholder, price_hint) =
                    super::super::order_prices::unit_price_guidance(
                        &self.agreements,
                        has_supplier,
                        currency,
                        &item_ref,
                        &qty,
                        today,
                    );
                let fields = LINE_FIELDS.map(|name| {
                    let (title, aria) = match name {
                        "description" => ("Description", "description"),
                        "external_item_ref" => ("Item reference", "item reference"),
                        "quantity" => ("Quantity", "quantity"),
                        "unit" => ("Unit", "unit"),
                        "unit_price" => ("Unit price", "unit price"),
                        _ => ("Tax code", "tax code"),
                    };
                    let control = Field::named(line_name(row, name))
                        .id(format!("order_lines_{row}_{name}"))
                        .label(title)
                        .aria_label(format!("Line {} {aria}", position + 1))
                        .value(value(&line_name(row, name)));
                    match name {
                        "external_item_ref" if !item_ref_suggestions.is_empty() => {
                            control.attr("list", "order-item-ref-suggestions")
                        }
                        "quantity" => control.attr("inputmode", "decimal"),
                        "unit_price" => {
                            let control = control
                                .attr("inputmode", "decimal")
                                .hint(price_hint.clone());
                            match &price_placeholder {
                                Some(placeholder) => control.placeholder(placeholder.clone()),
                                None => control,
                            }
                        }
                        "tax_code_id" => control.kind(InputKind::Select).prompt("None").options(
                            self.taxes
                                .iter()
                                .map(|t| Choice::new(&t.code, t.id.to_string()))
                                .collect(),
                        ),
                        _ => control,
                    }
                });
                let number = (position + 1).to_string();
                let label = format!("Remove line {number}");
                let remove = if crowded {
                    super::render(&IconButton {
                        id: &format!("order-line-{row}-remove"),
                        event: "remove_order_line",
                        name: "line",
                        value: &row.to_string(),
                        aria_label: &label,
                        ..IconButton::delete("Remove line")
                    })?
                } else {
                    Html::EMPTY
                };
                Ok(DraftLine {
                    row,
                    heading: format!("Line {number}"),
                    fields,
                    remove,
                })
            })
            .collect()
    }
    /// A row with nothing typed in any of its text inputs is not a line.
    pub(super) fn line_blank(&self, row: u32) -> bool {
        LINE_FIELDS[..5].iter().all(|field| {
            self.form
                .get(&line_name(row, field))
                .is_none_or(|value| value.trim().is_empty())
        })
    }
    pub(super) fn remove_line(&mut self, row: u32) {
        if !self.draft.contains(row) {
            return;
        }
        if !self.draft.remove(row) {
            // The only row is cleared rather than removed.
            self.form
                .retain(|key, _| !key.starts_with(&format!("order[lines][{row}][")));
        }
        line_draft::keep_known(&mut self.form, "order", &self.draft);
    }
    /// Adds the rows pasted from a spreadsheet after the lines already typed.
    /// A refusal leaves the draft and the pasted text as they were.
    pub(super) fn paste_lines(&mut self) {
        let sheet =
            line_draft::parse_paste(self.form.get("order[paste]").map_or("", String::as_str));
        if sheet.is_empty() {
            // TODO(copy): no existing sentence for an empty paste.
            self.flash
                .error("Paste rows copied from a spreadsheet first.");
            return;
        }
        let mut values = Vec::with_capacity(sheet.len());
        for (index, cells) in sheet.iter().enumerate() {
            if cells.len() > LINE_FIELDS.len() {
                // TODO(copy): no existing sentence for a pasted row with extra columns.
                self.flash.error(format!(
                    "Pasted line {} has {} columns. Use at most six: description, item reference, quantity, unit, unit price and tax code.",
                    index + 1,
                    cells.len()
                ));
                return;
            }
            let mut row: Vec<String> = cells.clone();
            if let Some(code) = row.get(5).filter(|code| !code.is_empty()) {
                let Some(tax) = self
                    .taxes
                    .iter()
                    .find(|tax| tax.code.eq_ignore_ascii_case(code))
                else {
                    // TODO(copy): no existing sentence for an unknown pasted tax code.
                    self.flash.error(format!(
                        "Pasted line {}: tax code {code} is not set up for this company.",
                        index + 1
                    ));
                    return;
                };
                row[5] = tax.id.to_string();
            }
            values.push(row);
        }
        let blank: Vec<u32> = self
            .draft
            .rows()
            .iter()
            .copied()
            .filter(|row| self.line_blank(*row))
            .collect();
        if self.draft.rows().len() - blank.len() + values.len() > line_draft::MAX_LINES {
            self.flash.error(too_many_lines());
            return;
        }
        self.draft.drop_blank(|row| blank.contains(&row));
        for cells in values {
            if let Some(row) = self.draft.add() {
                for (field, cell) in LINE_FIELDS.iter().zip(cells) {
                    self.form.insert(line_name(row, field), cell);
                }
            }
        }
        self.form.remove("order[paste]");
        line_draft::keep_known(&mut self.form, "order", &self.draft);
    }
}
