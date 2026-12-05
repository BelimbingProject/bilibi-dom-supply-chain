//! The confirmation a purchase-order transition shows before it runs.
use super::order::Action;
use super::orders::supplier;
use super::render;
use crate::Order;
use bilibi_database::Result;
use bilibi_ui::{ConfirmDialog, Html};

pub(super) fn dialog(order: &Order, action: Action) -> Result<Html> {
    let subject = format!("Purchase order {}", order.order_number);
    let (consequence, detail, confirm, working) = match action {
        Action::Submit => (
            format!("{subject} will be submitted for approval."),
            "Its supplier, currency and lines are fixed from then on unless an approver returns it.",
            "Submit",
            "Submitting…",
        ),
        Action::Approve => (
            format!("{subject} will be approved."),
            "From then on it changes only through a recorded amendment. This cannot be undone.",
            "Approve",
            "Approving…",
        ),
        Action::Return => (
            format!("{subject} will go back to draft."),
            "The submitter sees your reason and may resubmit it.",
            "Return",
            "Returning…",
        ),
        Action::Send => (
            format!("{subject} will be marked as sent to {}.", supplier(order)),
            "Receipts can be recorded against it from then on. This cannot be undone.",
            "Mark sent",
            "Marking…",
        ),
        Action::Close => (
            format!("{subject} will be closed."),
            "No further receipt can be recorded against it. This cannot be undone.",
            "Close",
            "Closing…",
        ),
        Action::Cancel => (
            format!("{subject} will be cancelled."),
            "It keeps its number, lines and history. This cannot be undone.",
            "Cancel order",
            "Cancelling…",
        ),
    };
    render(&ConfirmDialog {
        id: "order-confirm",
        consequence: &consequence,
        detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}
