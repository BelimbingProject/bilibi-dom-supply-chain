//! The draft purchase order's line editor configuration: its inputs,
//! spreadsheet tax-code lookup, and per-row price guidance and choices.
use super::super::line_editor::{LineField, LineKind};
use super::Orders;
use bilibi_database::Result;
use bilibi_ui::{Choice, Field, Html, InputKind};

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
            choice: false,
        },
        LineField {
            name: "external_item_ref",
            title: "Item reference",
            aria: "item reference",
            choice: false,
        },
        LineField {
            name: "quantity",
            title: "Quantity",
            aria: "quantity",
            choice: false,
        },
        LineField {
            name: "unit",
            title: "Unit",
            aria: "unit",
            choice: false,
        },
        LineField {
            name: "unit_price",
            title: "Unit price",
            aria: "unit price",
            choice: false,
        },
        LineField {
            name: "tax_code_id",
            title: "Tax code",
            aria: "tax code",
            choice: true,
        },
        LineField {
            name: "requested_on",
            title: "Requested date",
            aria: "requested date",
            choice: false,
        },
        LineField {
            name: "confirmed_on",
            title: "Confirmed date",
            aria: "confirmed date",
            choice: false,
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

impl Orders {
    pub(super) fn paste_lines(&mut self) -> std::result::Result<(), String> {
        let taxes = &self.taxes;
        self.lines.paste(&mut self.form, |_, code, row| {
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
            "requested_on" | "confirmed_on" => control.kind(InputKind::Date),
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
