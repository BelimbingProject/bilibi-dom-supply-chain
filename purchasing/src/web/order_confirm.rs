//! The confirmation a purchase-order transition shows before it runs.
use super::order::Action;
use super::orders::supplier;
use super::render;
use crate::Order;
use bilibi_database::Result;
use bilibi_ui::{ConfirmDialog, Html};

/// The confirmation of an email, worded from its preview alone.
pub(super) fn email(question: &str, detail: &str) -> Result<Html> {
    confirmation(question, detail, "Send email", "Sending…")
}

pub(super) fn dialog(order: &Order, action: Action, requires_approval: bool) -> Result<Html> {
    let subject = format!("purchase order #{}", order.order_number);
    let total = format!(
        "{} {}",
        order.currency_code,
        bilibi_locale::money(order.total, order.minor_units),
    );
    let (consequence, detail, confirm, working) = match (action, requires_approval) {
        (Action::Submit, false) => (
            format!(
                "Confirm purchase order #{} for {total}?",
                order.order_number
            ),
            format!("Supplier: {}", supplier(order)),
            "Confirm order",
            "Confirming…",
        ),
        (Action::Submit, true) => (
            format!(
                "Send purchase order #{} for {total} for approval?",
                order.order_number
            ),
            format!("Supplier: {}", supplier(order)),
            "Send for approval",
            "Sending…",
        ),
        // Only a preview can word it; see `email`.
        (Action::Email, _) => return Ok(Html::EMPTY),
        (Action::Send, _) => (
            format!("Mark {subject} as sent to {}?", supplier(order)),
            "Use this for an order you already sent outside Bilibi.".into(),
            "Mark sent",
            "Marking…",
        ),
        (Action::Close, _) => (
            format!("Close {subject}?"),
            "You can’t receive more goods and the supplier won’t be notified.".into(),
            "Close",
            "Closing…",
        ),
        (Action::Cancel, _) => (
            format!("Cancel {subject}?"),
            if order.sent_at.is_some() || order.status.is_open_delivery() {
                "Tell the supplier directly because Bilibi won’t send a cancellation.".into()
            } else {
                "This cannot be undone.".into()
            },
            "Cancel order",
            "Cancelling…",
        ),
    };
    confirmation(&consequence, &detail, confirm, working)
}

fn confirmation(consequence: &str, detail: &str, confirm: &str, working: &str) -> Result<Html> {
    render(&ConfirmDialog {
        id: "order-confirm",
        consequence,
        detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}
