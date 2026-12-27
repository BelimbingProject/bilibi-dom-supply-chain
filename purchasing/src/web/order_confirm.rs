//! The confirmation a purchase-order transition shows before it runs.
use super::order::Action;
use super::orders::supplier;
use super::render;
use crate::Order;
use bilibi_database::Result;
use bilibi_ui::{ConfirmDialog, Html};

pub(super) fn dialog(order: &Order, action: Action, recipient: &str) -> Result<Html> {
    let subject = format!("Purchase order #{}", order.order_number);
    let total = format!(
        "{} {}",
        bilibi_locale::money(order.total, order.minor_units),
        order.currency_code,
    );
    let (consequence, detail, confirm, working) = match action {
        Action::Submit {
            requires_approval: false,
        } => (
            format!(
                "Confirm purchase order #{} for {total}?",
                order.order_number
            ),
            format!("Supplier: {}", supplier(order)),
            "Confirm order",
            "Confirming…",
        ),
        Action::Submit {
            requires_approval: true,
        } => (
            format!(
                "Send purchase order #{} for {total} for approval?",
                order.order_number
            ),
            format!("Supplier: {}", supplier(order)),
            "Send for approval",
            "Sending…",
        ),
        Action::Email => (
            format!(
                "Email purchase order #{} for {total} to {}?",
                order.order_number,
                supplier(order)
            ),
            recipient.to_owned(),
            "Send email",
            "Sending…",
        ),
        Action::Send => (
            format!("Mark {subject} as sent to {}?", supplier(order)),
            "Use this for an order you already sent outside Bilibi.".into(),
            "Mark sent",
            "Marking…",
        ),
        Action::Close => (
            format!("Close {subject}?"),
            "No further receipts can be recorded against it.".into(),
            "Close",
            "Closing…",
        ),
        Action::Cancel => (
            format!("Cancel {subject}?"),
            "This cannot be undone.".into(),
            "Cancel order",
            "Cancelling…",
        ),
    };
    render(&ConfirmDialog {
        id: "order-confirm",
        consequence: &consequence,
        detail: &detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}
