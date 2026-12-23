//! Selected delivery notice detail card, rejection form and confirmation
//! dialog for `/supply-chain/delivery-notices`.
use super::render;
use crate::{DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, Forwarder, FreightStatus};
use bilibi_database::Result;
use bilibi_ui::{Button, ButtonVariant, ConfirmDialog, Fact, Facts, Field, Form, Html, InputKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    Notice(i64),
    Bill(i64),
}

pub(super) struct PendingRejection {
    pub(super) target: Rejection,
    pub(super) reason: String,
}

pub(super) fn selected_card(
    notice: Option<&DeliveryNotice>,
    forwarders: &[Forwarder],
    can_approve: bool,
    can_configure: bool,
) -> Result<Html> {
    let Some(notice) = notice else {
        return Ok(Html::EMPTY);
    };
    let display = bilibi_datetime::DisplayContext::anonymous();
    let mut facts = Facts {
        id: "notice-facts",
        items: vec![
            Fact {
                title: "Order",
                id: "notice-order",
                value: Html::text(&format!("PO #{}", notice.order_number)),
            },
            Fact {
                title: "Supplier",
                id: "notice-supplier",
                value: Html::text(&notice.supplier_code),
            },
            Fact {
                title: "Status",
                id: "notice-status",
                value: Html::text(notice.status.as_str()),
            },
            Fact {
                title: "Forwarder",
                id: "notice-forwarder",
                value: Html::text(notice.forwarder_code.as_deref().unwrap_or("Not assigned")),
            },
            Fact {
                title: "Expected",
                id: "notice-expected",
                value: Html::text(
                    &notice
                        .expected_on
                        .as_deref()
                        .map_or("—".into(), |d| super::format_date(&display, d)),
                ),
            },
        ],
    };
    for kind in DeliveryDocumentKind::ALL {
        let value = match notice.documents.get(&kind) {
            Some(id) => {
                super::delivery_documents::download_link(kind, &format!("/media/attachments/{id}"))?
            }
            None => Html::text("None"),
        };
        facts.items.push(Fact {
            title: kind.label(),
            id: kind.as_str(),
            value,
        });
    }
    let facts = render(&facts)?;
    let lines = notice
        .lines
        .iter()
        .map(|line| {
            format!(
                "{} {} of {} {} (open {})",
                line.line_number,
                super::format_qty(line.quantity),
                super::format_qty(line.ordered),
                line.unit,
                super::format_qty(line.open)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let mut actions = Html::EMPTY;
    if notice.status == DeliveryStatus::Submitted && can_approve {
        actions.push(&render(&Button {
            id: "notice-accept",
            button_type: "button",
            event: "accept_notice",
            name: "notice_id",
            value: &notice.id.to_string(),
            body: Html::text("Accept"),
            ..Button::default()
        })?);
        actions.push(&rejection_form(
            "reject_notice",
            "notice_id",
            notice.id,
            "notice",
        )?);
    }
    if can_configure && !forwarders.is_empty() {
        let choices: Vec<bilibi_ui::Choice> = forwarders
            .iter()
            .filter(|forwarder| forwarder.active)
            .map(|forwarder| bilibi_ui::Choice::new(&forwarder.name, forwarder.id.to_string()))
            .collect();
        if !choices.is_empty() {
            actions.push(&render(
                &Field::named("forwarder_id")
                    .id("notice-forwarder-choice")
                    .label("Forwarder")
                    .kind(InputKind::Select)
                    .options(choices),
            )?);
            actions.push(&render(&Button {
                id: "notice-assign",
                button_type: "button",
                event: "assign_forwarder",
                name: "notice_id",
                value: &notice.id.to_string(),
                body: Html::text("Assign"),
                ..Button::default()
            })?);
        }
    }
    let mut bills = Html::EMPTY;
    for bill in &notice.bills {
        bills.push(&Html::text(&format!(
            "Bill #{} {} {} [{}] ",
            bill.bill_number,
            bilibi_locale::money(bill.amount, bill.minor_units),
            bill.currency_code,
            bill.status.as_str()
        )));
        if bill.status == FreightStatus::Submitted && can_approve {
            bills.push(&render(&Button {
                id: &format!("bill-accept-{}", bill.id),
                button_type: "button",
                event: "accept_bill",
                name: "bill_id",
                value: &bill.id.to_string(),
                body: Html::text("Accept"),
                ..Button::default()
            })?);
            bills.push(&rejection_form(
                "reject_bill",
                "bill_id",
                bill.id,
                &format!("bill-{}", bill.id),
            )?);
        }
    }
    let mut body = facts;
    body.push(&Html::text(&format!("Lines: {lines}")));
    body.push(&bills);
    body.push(&actions);
    render(&bilibi_ui::Card {
        id: "notice-detail",
        body,
        ..bilibi_ui::Card::default()
    })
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
