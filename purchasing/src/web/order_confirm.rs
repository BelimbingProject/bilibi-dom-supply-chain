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

pub(super) fn dialog(order: &Order, action: Action) -> Result<Html> {
    let subject = format!("purchase order #{}", order.order_number);
    let total = format!(
        "{} {}",
        order.currency_code,
        bilibi_locale::money(order.total, order.minor_units),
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
        // Only a preview can word it; see `email`.
        Action::Email => return Ok(Html::EMPTY),
        Action::Send => (
            format!("Mark {subject} as sent to {}?", supplier(order)),
            "Use this for an order you already sent outside Bilibi.".into(),
            "Mark sent",
            "Marking…",
        ),
        Action::Close => (
            format!("Close {subject}?"),
            "You can’t receive more goods and the supplier won’t be notified.".into(),
            "Close",
            "Closing…",
        ),
        Action::Cancel => (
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
