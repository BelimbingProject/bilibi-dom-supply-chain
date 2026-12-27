//! The draft purchase order's line editor: the rows drawn from the server-kept
//! draft (`line_draft.rs`), and the Remove and Paste events that change it.
use super::super::line_draft::{self, LineDraft, MAX_LINES};
use super::super::Flash;
use super::Orders;
use crate::TaxCode;
use bilibi_database::Result;
use bilibi_ui::{Choice, Field, Html, IconButton, InputKind};
use std::collections::{BTreeMap, HashMap};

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

fn format_error(label: &str, message: &str) -> String {
    if label.is_empty() {
        message.to_owned()
    } else if message.ends_with(['.', '!', '?']) {
        format!("{label}: {message}")
    } else {
        format!("{label} {message}.")
    }
}

fn field_label(field: &str) -> String {
    let words = field.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The sentence for a refused save. Line errors name the 1-based line the
/// dialog shows, in line order; header and custom-field errors keep their
/// field names, and a record-level refusal keeps the operation's sentence.
pub(super) fn refusal_text(fields: &BTreeMap<String, Vec<String>>) -> String {
    let mut header = Vec::new();
    let mut numbered: Vec<(usize, String)> = Vec::new();
    for (field, messages) in fields {
        if field == "record" {
            continue;
        }
        if let Some((number, name)) = field
            .strip_prefix("lines.")
            .and_then(|rest| rest.split_once('.'))
            .and_then(|(index, name)| Some((index.parse::<usize>().ok()?.checked_add(1)?, name)))
        {
            let label = format!("Line {number} {}", name.replace('_', " "));
            for message in messages {
                numbered.push((number, format_error(&label, message)));
            }
        } else {
            let label = field_label(field);
            for message in messages {
                header.push(format_error(&label, message));
            }
        }
    }
    if header.is_empty() && numbered.is_empty() {
        return fields
            .get("record")
            .filter(|messages| !messages.is_empty())
            .map_or_else(
                || "Check the values entered.".to_owned(),
                |messages| messages.join(" "),
            );
    }
    numbered.sort_by_key(|(number, _)| *number);
    header.extend(numbered.into_iter().map(|(_, text)| text));
    header.join(" ")
}

fn row_blank(form: &HashMap<String, String>, row: u32) -> bool {
    LINE_FIELDS.iter().all(|field| {
        form.get(&line_name(row, field))
            .is_none_or(|value| value.trim().is_empty())
    })
}

fn apply_paste(
    draft: &mut LineDraft,
    form: &mut HashMap<String, String>,
    taxes: &[TaxCode],
    flash: &mut Flash,
) {
    let sheet = line_draft::parse_paste(form.get("order[paste]").map_or("", String::as_str));
    if sheet.is_empty() {
        flash.error(
            "There are no rows to add. Paste at least one row from a spreadsheet, then choose Add pasted lines.",
        );
        return;
    }
    let mut values = Vec::with_capacity(sheet.len());
    for (index, cells) in sheet.iter().enumerate() {
        if cells.len() > LINE_FIELDS.len() {
            flash.error(format!(
                "Pasted row {} has {} columns, so nothing was added. Remove the extra columns to leave at most 6: description, item reference, quantity, unit, unit price and tax code.",
                index + 1,
                cells.len()
            ));
            return;
        }
        let mut row: Vec<String> = cells.clone();
        if let Some(code) = row.get(5).filter(|code| !code.is_empty()) {
            let Some(tax) = taxes.iter().find(|tax| tax.code.eq_ignore_ascii_case(code)) else {
                flash.error(format!(
                    "Tax code {code} on pasted row {} is not active for this company, so nothing was added. Change or clear that code, or check the active tax codes in Suppliers.",
                    index + 1
                ));
                return;
            };
            row[5] = tax.id.to_string();
        }
        values.push(row);
    }
    let blank: Vec<u32> = draft
        .rows()
        .iter()
        .copied()
        .filter(|row| row_blank(form, *row))
        .collect();
    if draft.rows().len() - blank.len() + values.len() > line_draft::MAX_LINES {
        flash.error(too_many_lines());
        return;
    }
    draft.drop_blank(|row| blank.contains(&row));
    for cells in values {
        if let Some(row) = draft.add() {
            for (field, cell) in LINE_FIELDS.iter().zip(cells) {
                form.insert(line_name(row, field), cell);
            }
        }
    }
    form.remove("order[paste]");
    line_draft::keep_known(form, "order", draft);
    *flash = Default::default();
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
    /// A row with nothing entered in any of its fields is not a line.
    pub(super) fn line_blank(&self, row: u32) -> bool {
        row_blank(&self.form, row)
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
        apply_paste(
            &mut self.draft,
            &mut self.form,
            &self.taxes,
            &mut self.flash,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn tax(id: i64, code: &str) -> TaxCode {
        TaxCode {
            id,
            code: code.to_owned(),
            name: code.to_owned(),
            rate: Decimal::ZERO,
            active: true,
            company_id: 1,
        }
    }

    #[test]
    fn refusal_text_includes_header_custom_and_sorted_line_errors() {
        let header_only = BTreeMap::from([
            ("currency_code".into(), vec!["has invalid format".into()]),
            ("supplier_id".into(), vec!["can't be blank".into()]),
        ]);
        assert_eq!(
            refusal_text(&header_only),
            "Currency code has invalid format. Supplier id can't be blank."
        );

        let combined = BTreeMap::from([
            (
                "custom_fields".into(),
                vec!["cost_center can't be blank".into()],
            ),
            ("lines.1.description".into(), vec!["can't be blank".into()]),
            ("lines.9.unit".into(), vec!["can't be blank".into()]),
            (
                "lines.0.unit_price".into(),
                vec!["No active price agreement matched.".into()],
            ),
            ("record".into(), vec!["ignored summary".into()]),
            ("supplier_id".into(), vec!["can't be blank".into()]),
        ]);
        assert_eq!(
            refusal_text(&combined),
            "Custom fields cost_center can't be blank. Supplier id can't be blank. \
             Line 1 unit price: No active price agreement matched. \
             Line 2 description can't be blank. Line 10 unit can't be blank."
        );

        let record_only =
            BTreeMap::from([("record".into(), vec!["Choose an active supplier.".into()])]);
        assert_eq!(refusal_text(&record_only), "Choose an active supplier.");
        assert_eq!(refusal_text(&BTreeMap::new()), "Check the values entered.");
    }

    #[test]
    fn row_blank_treats_chosen_tax_code_as_non_blank() {
        let mut form = HashMap::new();
        assert!(row_blank(&form, 0));

        form.insert(line_name(0, "description"), "   ".into());
        assert!(row_blank(&form, 0));

        form.insert(line_name(0, "tax_code_id"), "7".into());
        assert!(!row_blank(&form, 0));
    }

    #[test]
    fn apply_paste_clears_prior_error_and_keeps_tax_only_row() {
        let mut draft = LineDraft::default();
        let mut form = HashMap::from([(line_name(0, "tax_code_id"), "7".into())]);
        let taxes = vec![tax(7, "VAT")];
        let mut flash = Flash::default();

        apply_paste(&mut draft, &mut form, &taxes, &mut flash);
        assert_eq!(
            flash.map().error,
            "There are no rows to add. Paste at least one row from a spreadsheet, then choose Add pasted lines."
        );

        form.insert(
            "order[paste]".into(),
            "Bolt\tB-1\t5\tea\t2.00\tVAT\textra".into(),
        );
        apply_paste(&mut draft, &mut form, &taxes, &mut flash);
        assert!(flash.map().error.contains("Pasted row 1 has 7 columns"));
        assert_eq!(draft.rows(), &[0]);

        form.insert("order[paste]".into(), "Bolt\tB-1\t5\tea\t2.00\tNOPE".into());
        apply_paste(&mut draft, &mut form, &taxes, &mut flash);
        assert!(flash
            .map()
            .error
            .contains("Tax code NOPE on pasted row 1 is not active for this company"));
        assert_eq!(draft.rows(), &[0]);

        form.insert("order[paste]".into(), "Bolt\tB-1\t5\tea\t2.00\tvat".into());
        apply_paste(&mut draft, &mut form, &taxes, &mut flash);
        assert_eq!(flash.map().error, "");
        assert!(!form.contains_key("order[paste]"));
        assert_eq!(draft.rows(), &[0, 1]);
        assert_eq!(
            form.get(&line_name(0, "tax_code_id")).map(String::as_str),
            Some("7")
        );
        assert_eq!(
            form.get(&line_name(1, "description")).map(String::as_str),
            Some("Bolt")
        );
        assert_eq!(
            form.get(&line_name(1, "tax_code_id")).map(String::as_str),
            Some("7")
        );
    }
}
