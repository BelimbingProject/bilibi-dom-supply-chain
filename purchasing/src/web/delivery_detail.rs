//! The parts of one delivery notice's page (`delivery_notice`): the progress
//! of a line, the decision and forwarder forms, the freight bill cards and
//! the rejection dialog.
use super::render;
use crate::{DeliveryLine, DeliveryNotice, Forwarder, FreightStatus};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    Attrs, Button, ButtonVariant, Choice, Combobox, ConfirmDialog, Fact, Facts, Field, Form, Html,
    InputKind, ProgressBar, StatusKind,
};
use rust_decimal::{prelude::ToPrimitive, Decimal};

#[derive(Template)]
#[template(path = "delivery_detail.html")]
struct DetailCard<'a> {
    id: &'a str,
    title: &'a str,
    actions: Html,
    in_section: bool,
    parts: Vec<Html>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    Notice(i64),
    Bill(i64),
}

pub(super) struct PendingRejection {
    pub(super) target: Rejection,
    pub(super) reason: String,
}

/// "300 of 500 kg": what has arrived of what one line announced.
pub(super) fn progress_text(line: &DeliveryLine) -> String {
    format!(
        "{} of {} {}",
        bilibi_locale::quantity(line.arrived.normalize()),
        bilibi_locale::quantity(line.quantity.normalize()),
        line.unit
    )
}

/// The same as a bar, with what is still to come under it.
pub(super) fn progress(line: &DeliveryLine, id: &str) -> Result<Html> {
    // A bar counts whole steps, so both sides are scaled by the four decimals
    // a quantity holds.
    let steps = |value: Decimal| {
        (value * Decimal::from(10_000))
            // money-rounding: a quantity scaled to whole bar steps, never money
            .trunc()
            .to_i64()
            .unwrap_or(i64::MAX)
    };
    let to_come = line.to_come();
    let caption = if line.arrived >= line.quantity {
        "All arrived".to_owned()
    } else if to_come.is_zero() {
        "Nothing more to come".to_owned()
    } else {
        format!(
            "{} {} to come",
            bilibi_locale::quantity(to_come.normalize()),
            line.unit
        )
    };
    render(&ProgressBar {
        id,
        label: &progress_text(line),
        value: steps(line.arrived.min(line.quantity)),
        max: steps(line.quantity),
        caption: &caption,
        kind: if line.arrived >= line.quantity {
            StatusKind::Success
        } else {
            StatusKind::Info
        },
    })
}

/// Accept, and the form that rejects with a reason.
pub(super) fn decision(notice: &DeliveryNotice) -> Result<(Html, Html)> {
    Ok((
        render(&Button {
            id: "notice-accept",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "accept_notice",
            body: Html::text("Accept"),
            ..Button::default()
        })?,
        rejection_form("reject_notice", "notice_id", notice.id, "notice")?,
    ))
}

/// The form that assigns one of the company's active forwarders, or nothing
/// when it has none.
pub(super) fn assign_form(
    notice: &DeliveryNotice,
    forwarders: &[Forwarder],
    assign_error: Option<&str>,
) -> Result<Html> {
    let choices: Vec<Choice> = forwarders
        .iter()
        .filter(|forwarder| forwarder.active)
        .map(|forwarder| {
            Choice::new(&forwarder.name, forwarder.id.to_string()).detail(&forwarder.code)
        })
        .collect();
    if choices.is_empty() {
        return Ok(Html::EMPTY);
    }
    let selected = notice
        .forwarder_id
        .filter(|id| {
            forwarders
                .iter()
                .any(|forwarder| forwarder.active && forwarder.id == *id)
        })
        .map(|id| id.to_string())
        .unwrap_or_else(|| {
            if choices.len() == 1 {
                choices[0].value.clone()
            } else {
                String::new()
            }
        });
    let mut choice = Combobox::new("notice-forwarder-choice", "forwarder_id")
        .label("Forwarder")
        .value(selected)
        .options(choices)
        .attrs(Attrs {
            required: true,
            ..Attrs::default()
        });
    if let Some(message) = assign_error {
        choice = choice.errors(vec![message.to_owned()]);
    }
    render(&Form {
        id: "notice-assign-form",
        event: "assign_forwarder",
        body: render(&choice)?,
        actions: render(&Button {
            id: "notice-assign",
            button_type: "submit",
            body: Html::text("Assign"),
            ..Button::default()
        })?,
        ..Form::default()
    })
}

/// One card per freight bill raised against the notice.
pub(super) fn bill_cards(notice: &DeliveryNotice, can_approve: bool) -> Result<Vec<Html>> {
    let mut cards = Vec::new();
    for bill in &notice.bills {
        let mut bill_parts = vec![render(&Facts {
            id: &format!("bill-facts-{}", bill.id),
            items: vec![
                Fact {
                    title: "Forwarder",
                    id: &format!("bill-forwarder-{}", bill.id),
                    value: Html::text(&bill.forwarder_code),
                },
                Fact {
                    title: "Amount",
                    id: &format!("bill-amount-{}", bill.id),
                    value: Html::text(&format!(
                        "{} {}",
                        bilibi_locale::money(bill.amount, bill.minor_units),
                        bill.currency_code
                    )),
                },
                Fact {
                    title: "Status",
                    id: &format!("bill-status-{}", bill.id),
                    value: super::portal::freight_badge(bill.status)?,
                },
            ],
        })?];
        let mut bill_actions = Html::EMPTY;
        if bill.status == FreightStatus::Submitted && can_approve {
            bill_actions.push(&render(&Button {
                id: &format!("bill-accept-{}", bill.id),
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "accept_bill",
                name: "bill_id",
                value: &bill.id.to_string(),
                body: Html::text("Accept"),
                ..Button::default()
            })?);
            bill_parts.push(rejection_form(
                "reject_bill",
                "bill_id",
                bill.id,
                &format!("bill-{}", bill.id),
            )?);
        }
        let bill_title = format!("Freight bill #{}", bill.bill_number);
        cards.push(render(&DetailCard {
            id: &format!("bill-detail-{}", bill.id),
            title: &bill_title,
            actions: bill_actions,
            in_section: false,
            parts: bill_parts,
        })?);
    }
    Ok(cards)
}

fn rejection_form(event: &'static str, id_name: &str, id: i64, prefix: &str) -> Result<Html> {
    let mut body = Html::EMPTY;
    body.push(&render(
        &Field::named(id_name)
            .id(format!("{prefix}-id"))
            .kind(InputKind::Hidden)
            .value(id.to_string()),
    )?);
    body.push(&render(
        &Field::named("reason")
            .id(format!("{prefix}-reason"))
            .label("Reason")
            .required()
            .attr("maxlength", "1000"),
    )?);
    let form = format!("{prefix}-reject");
    render(&Form {
        id: form.as_str(),
        event,
        body,
        actions: render(&Button {
            id: &format!("{prefix}-reject-submit"),
            button_type: "submit",
            variant: ButtonVariant::Danger,
            body: Html::text("Reject"),
            ..Button::default()
        })?,
        ..Form::default()
    })
}

pub(super) fn dialog(pending: Option<&PendingRejection>) -> Result<Html> {
    let Some(pending) = pending else {
        return Ok(Html::EMPTY);
    };
    let (subject, confirm) = match pending.target {
        Rejection::Notice(_) => ("delivery notice", "Reject notice"),
        Rejection::Bill(_) => ("freight bill", "Reject bill"),
    };
    let consequence = format!("This {subject} will be rejected.");
    render(&ConfirmDialog {
        id: "delivery-reject-confirm",
        consequence: &consequence,
        detail: "Your reason is recorded and shown to the party that submitted it. This cannot be undone.",
        confirm,
        working: "Rejecting…",
        confirm_event: "confirm_decision",
        cancel_event: "dismiss_decision",
    })
}
