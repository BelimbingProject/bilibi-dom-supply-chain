//! The draft purchase order's line editor configuration: its inputs,
//! spreadsheet tax-code lookup, and per-row price guidance and choices.
use super::super::line_editor::{FieldKind, LineEditor, LineField, LineKind};
use super::Orders;
use crate::TaxCode;
use bilibi_database::Result;
use bilibi_ui::{Choice, Field, Html, InputKind};
use std::collections::HashMap;

/// The New purchase order dialog's line inputs, in the order of its columns and
/// of a pasted row.
pub(super) static LINES: LineKind = LineKind {
    form: "order",
    noun: "purchase order",
    fields: &[
        LineField {
            name: "description",
            title: "Description",
            aria: "description",
            kind: FieldKind::Text,
        },
        LineField {
            name: "external_item_ref",
            title: "Item reference",
            aria: "item reference",
            kind: FieldKind::Text,
        },
        LineField {
            name: "quantity",
            title: "Quantity",
            aria: "quantity",
            kind: FieldKind::Text,
        },
        LineField {
            name: "unit",
            title: "Unit",
            aria: "unit",
            kind: FieldKind::Text,
        },
        LineField {
            name: "unit_price",
            title: "Unit price",
            aria: "unit price",
            kind: FieldKind::Text,
        },
        LineField {
            name: "tax_code_id",
            title: "Tax code",
            aria: "tax code",
            kind: FieldKind::Choice,
        },
        LineField {
            name: "requested_on",
            title: "Requested date",
            aria: "requested date",
            kind: FieldKind::Date,
        },
        LineField {
            name: "confirmed_on",
            title: "Confirmed date",
            aria: "confirmed date",
            kind: FieldKind::Date,
        },
    ],
    add_event: "add_order_line",
    remove_event: "remove_order_line",
    paste_event: "paste_order_lines",
};

/// What the page knows that a line's inputs depend on.
#[derive(Clone, Copy)]
pub(super) struct LineGuide<'a> {
    pub(super) item_ref_suggestions: &'a [String],
    pub(super) currency: &'a str,
    pub(super) today: &'a str,
    pub(super) has_supplier: bool,
}

fn paste_order_lines(
    lines: &mut LineEditor,
    form: &mut HashMap<String, String>,
    taxes: &[TaxCode],
) -> std::result::Result<(), String> {
    lines.paste(form, |_, code, row| {
        taxes
            .iter()
            .find(|tax| tax.code.eq_ignore_ascii_case(code))
            .map(|tax| tax.id.to_string())
            .ok_or_else(|| {
                format!(
                    "Tax code {code} on pasted row {row} is not active for this company, so nothing was added. Change or clear that code, or check the active tax codes in Suppliers."
                )
            })
    })
}

impl Orders {
    pub(super) fn paste_lines(&mut self) -> std::result::Result<(), String> {
        paste_order_lines(&mut self.lines, &mut self.form, &self.taxes)
    }

    pub(super) fn draft_lines(&self, guide: LineGuide<'_>) -> Result<Html> {
        self.lines.view(&self.form, |field, row, control| {
            self.refine_line(field, row, control, guide)
        })
    }

    /// What an order line's input has beyond the plain control: the item
    /// reference suggestions, the price hint taken from the supplier's
    /// agreements for that row's item and quantity, and the tax code choices.
    fn refine_line(
        &self,
        field: &LineField,
        row: u32,
        control: Field,
        guide: LineGuide<'_>,
    ) -> Field {
        let LineGuide {
            item_ref_suggestions,
            currency,
            today,
            has_supplier,
        } = guide;
        match field.name {
            "external_item_ref" if !item_ref_suggestions.is_empty() => {
                control.attr("list", "order-item-ref-suggestions")
            }
            "quantity" => control.attr("inputmode", "decimal"),
            "unit_price" => {
                let (placeholder, hint) = super::super::order_prices::unit_price_guidance(
                    &self.agreements,
                    has_supplier,
                    currency,
                    &self.lines.value(&self.form, row, "external_item_ref"),
                    &self.lines.value(&self.form, row, "quantity"),
                    today,
                );
                let control = control.attr("inputmode", "decimal").hint(hint);
                match placeholder {
                    Some(placeholder) => control.placeholder(placeholder),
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn tax_code(id: i64, code: &str) -> TaxCode {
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
    fn paste_refuses_unreadable_requested_date_without_changing_draft() {
        let mut editor = LineEditor::new(&LINES);
        let mut form = HashMap::from([
            (editor.name(0, "description"), "Existing line".to_owned()),
            (
                "order[paste]".to_owned(),
                "Steel rod\tSR-1\t10\tkg\t5.00\tSST\t2026-12-15\t2026-12-18\n\
                 Copper wire\tCW-2\t4\tm\t3.50\t\t15/12/2026\t2026-12-20"
                    .to_owned(),
            ),
        ]);
        let taxes = [tax_code(7, "SST")];
        let pasted = form["order[paste]"].clone();

        let error = paste_order_lines(&mut editor, &mut form, &taxes).unwrap_err();
        assert!(error.contains("Requested date"), "{error}");
        assert!(error.contains("15/12/2026"), "{error}");
        assert!(error.contains("pasted row 2"), "{error}");
        assert_eq!(
            form.get("order[paste]").map(String::as_str),
            Some(pasted.as_str())
        );

        let taken = editor.take(&form, |v| (v("description"), v("requested_on")));
        assert_eq!(taken, vec![("Existing line".to_owned(), String::new())]);
    }

    #[test]
    fn paste_refuses_invalid_confirmed_date_and_preserves_paste_text() {
        for bad in ["2026-02-30", "15-Dec-2026"] {
            let mut editor = LineEditor::new(&LINES);
            let pasted = format!("Valves\tVL-9\t2\tpcs\t12.00\t\t2026-02-20\t{bad}");
            let mut form = HashMap::from([("order[paste]".to_owned(), pasted.clone())]);

            let error = paste_order_lines(&mut editor, &mut form, &[]).unwrap_err();
            assert!(error.contains("Confirmed date"), "{error}");
            assert!(error.contains(bad), "{error}");
            assert!(error.contains("pasted row 1"), "{error}");
            assert_eq!(
                form.get("order[paste]").map(String::as_str),
                Some(pasted.as_str())
            );

            let taken = editor.take(&form, |v| v("description"));
            assert!(taken.is_empty());
        }
    }

    #[test]
    fn paste_accepts_iso_dates_and_keeps_blank_or_omitted_dates_optional() {
        let mut editor = LineEditor::new(&LINES);
        let mut form = HashMap::from([(
            "order[paste]".to_owned(),
            "Steel rod\tSR-1\t10\tkg\t5.00\tSST\t2026-12-15\t2026-12-18\n\
             Copper wire\tCW-2\t4\tm\t3.50\t\t\t2026-12-22\n\
             Aluminium bar\tAB-4\t8\tm\t6.00\t\t2026-12-24\t\n\
             Brass nut\tBN-3\t100\tpcs\t0.25"
                .to_owned(),
        )]);
        let taxes = [tax_code(7, "SST")];

        paste_order_lines(&mut editor, &mut form, &taxes).unwrap();
        assert!(!form.contains_key("order[paste]"));

        let taken = editor.take(&form, |v| {
            (
                v("description"),
                v("tax_code_id"),
                v("requested_on"),
                v("confirmed_on"),
            )
        });
        assert_eq!(
            taken,
            vec![
                (
                    "Steel rod".to_owned(),
                    "7".to_owned(),
                    "2026-12-15".to_owned(),
                    "2026-12-18".to_owned(),
                ),
                (
                    "Copper wire".to_owned(),
                    String::new(),
                    String::new(),
                    "2026-12-22".to_owned(),
                ),
                (
                    "Aluminium bar".to_owned(),
                    String::new(),
                    "2026-12-24".to_owned(),
                    String::new(),
                ),
                (
                    "Brass nut".to_owned(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
            ]
        );
    }
}
