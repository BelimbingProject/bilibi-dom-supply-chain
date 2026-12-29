//! The draft purchase order's line editor configuration: its inputs,
//! spreadsheet tax-code lookup, and per-row price guidance and choices.
use super::super::line_editor::{FieldKind, LineEditor, LineField, LineKind};
use super::Orders;
use crate::{NewOrderLine, PriceAgreement, TaxCode};
use bilibi_database::Result;
use bilibi_ui::{params, Choice, Html, InputKind};
use std::collections::HashMap;

/// The draft purchase order dialog's line inputs, in the order of its columns
/// and of a pasted row.
pub(in super::super) const ORDER_LINE_FIELDS: &[LineField] = &[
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
];

pub(super) static LINES: LineKind = LineKind {
    form: "order",
    noun: "purchase order",
    fields: ORDER_LINE_FIELDS,
    add_event: "add_order_line",
    remove_event: "remove_order_line",
    paste_event: "paste_order_lines",
};

/// What the page knows that a line's inputs depend on.
#[derive(Clone, Copy)]
pub(in super::super) struct LineGuide<'a> {
    pub(in super::super) item_ref_suggestions: &'a [String],
    pub(in super::super) currency: &'a str,
    pub(in super::super) today: &'a str,
    pub(in super::super) has_supplier: bool,
}

pub(in super::super) fn paste_order_lines(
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

pub(in super::super) fn draft_order_lines(
    lines: &LineEditor,
    form: &HashMap<String, String>,
    taxes: &[TaxCode],
    agreements: &[PriceAgreement],
    guide: LineGuide<'_>,
) -> Result<Html> {
    let LineGuide {
        item_ref_suggestions,
        currency,
        today,
        has_supplier,
    } = guide;
    lines.view(form, |field, row, control| match field.name {
        "external_item_ref" if !item_ref_suggestions.is_empty() => {
            control.attr("list", "order-item-ref-suggestions")
        }
        "quantity" => control.attr("inputmode", "decimal"),
        "unit_price" => {
            let (placeholder, hint) = super::super::order_prices::unit_price_guidance(
                agreements,
                has_supplier,
                currency,
                &lines.value(form, row, "external_item_ref"),
                &lines.value(form, row, "quantity"),
                &lines.value(form, row, "unit_price"),
                today,
            );
            let control = control.attr("inputmode", "decimal").hint(hint);
            match placeholder {
                Some(placeholder) => control.placeholder(placeholder),
                None => control,
            }
        }
        "tax_code_id" => control.kind(InputKind::Select).prompt("None").options(
            taxes
                .iter()
                .map(|t| Choice::new(&t.code, t.id.to_string()))
                .collect(),
        ),
        _ => control,
    })
}

pub(in super::super) fn take_order_lines(
    lines: &mut LineEditor,
    form: &HashMap<String, String>,
) -> Vec<NewOrderLine> {
    lines.take(form, |v| NewOrderLine {
        description: v("description"),
        external_item_ref: v("external_item_ref"),
        quantity: v("quantity"),
        unit: v("unit"),
        unit_price: v("unit_price"),
        unit_weight: v("unit_weight"),
        tax_code_id: params::positive_id(Some(&v("tax_code_id"))),
        requested_on: Some(v("requested_on")),
        confirmed_on: Some(v("confirmed_on")),
        already_billed_quantity: String::new(),
    })
}

impl Orders {
    pub(super) fn paste_lines(&mut self) -> std::result::Result<(), String> {
        paste_order_lines(&mut self.lines, &mut self.form, &self.taxes)
    }

    pub(super) fn draft_lines(&self, guide: LineGuide<'_>) -> Result<Html> {
        draft_order_lines(
            &self.lines,
            &self.form,
            &self.taxes,
            &self.agreements,
            guide,
        )
    }
}
