//! Selected delivery notice detail card, rejection form and confirmation
//! dialog for `/supply-chain/delivery-notices`.
use super::render;
use crate::{DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, Forwarder, FreightStatus};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    Attrs, Button, ButtonVariant, Choice, Combobox, ConfirmDialog, Fact, Facts, Field, Form, Html,
    InputKind,
};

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

pub(super) fn selected_card(
    notice: Option<&DeliveryNotice>,
    forwarders: &[Forwarder],
    can_approve: bool,
    can_manage: bool,
    assign_error: Option<&str>,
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
                value: super::portal::delivery_badge(notice.status)?,
            },
            Fact {
                title: "Forwarder",
                id: "notice-forwarder",
                value: Html::text(
                    notice
                        .forwarder_name
                        .as_deref()
                        .or(notice.forwarder_code.as_deref())
                        .unwrap_or("Not assigned"),
                ),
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
    if !lines.is_empty() {
        facts.items.push(Fact {
            title: "Lines",
            id: "notice-lines",
            value: Html::text(&lines),
        });
    }
    let mut parts = vec![render(&facts)?];
    let mut card_actions = Html::EMPTY;
    if notice.status == DeliveryStatus::Submitted && can_approve {
        card_actions.push(&render(&Button {
            id: "notice-accept",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "accept_notice",
            name: "notice_id",
            value: &notice.id.to_string(),
            body: Html::text("Accept"),
            ..Button::default()
        })?);
        parts.push(rejection_form(
            "reject_notice",
            "notice_id",
            notice.id,
            "notice",
        )?);
    }
    if can_manage
        && !matches!(
            notice.status,
            DeliveryStatus::Cancelled | DeliveryStatus::Rejected
        )
        && !forwarders.is_empty()
    {
        let choices: Vec<Choice> = forwarders
            .iter()
            .filter(|forwarder| forwarder.active)
            .map(|forwarder| {
                Choice::new(&forwarder.name, forwarder.id.to_string()).detail(&forwarder.code)
            })
            .collect();
        if !choices.is_empty() {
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
            let mut form_body = render(
                &Field::named("notice_id")
                    .id(format!("notice-assign-id-{}", notice.id))
                    .kind(InputKind::Hidden)
                    .value(notice.id.to_string()),
            )?;
            let mut choice = Combobox::new(
                format!("notice-forwarder-choice-{}", notice.id),
                "forwarder_id",
            )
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
            form_body.push(&render(&choice)?);
            parts.push(render(&Form {
                id: &format!("notice-assign-form-{}", notice.id),
                event: "assign_forwarder",
                body: form_body,
                actions: render(&Button {
                    id: "notice-assign",
                    button_type: "submit",
                    body: Html::text("Assign"),
                    ..Button::default()
                })?,
                ..Form::default()
            })?);
        }
    }
    for bill in &notice.bills {
        let mut bill_parts = vec![render(&Facts {
            id: &format!("bill-facts-{}", bill.id),
            items: vec![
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
        parts.push(render(&DetailCard {
            id: &format!("bill-detail-{}", bill.id),
            title: &bill_title,
            actions: bill_actions,
            in_section: true,
            parts: bill_parts,
        })?);
    }
    let title = format!("Delivery notice #{}", notice.notice_number);
    render(&DetailCard {
        id: "notice-detail",
        title: &title,
        actions: card_actions,
        in_section: false,
        parts,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_notice(status: DeliveryStatus, forwarder_id: Option<i64>) -> DeliveryNotice {
        DeliveryNotice {
            id: 17,
            company_id: 1,
            notice_number: 4,
            order_id: 9,
            order_number: 12,
            supplier_id: 3,
            supplier_code: "SUP-1".into(),
            forwarder_id,
            forwarder_code: forwarder_id.map(|_| "FWD-1".into()),
            forwarder_name: forwarder_id.map(|_| "Swift Freight".into()),
            status,
            reference: None,
            expected_on: None,
            notes: None,
            documents: BTreeMap::new(),
            version: 1,
            submitted_at: None,
            decided_at: None,
            decision_reason: None,
            decided_by_user_id: None,
            created_by_user_id: 2,
            created_by_impersonator_id: None,
            inserted_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            order_open: true,
            lines: Vec::new(),
            events: Vec::new(),
            bills: Vec::new(),
        }
    }

    fn sample_forwarder(id: i64, code: &str, name: &str, active: bool) -> Forwarder {
        Forwarder {
            id,
            code: code.into(),
            name: name.into(),
            contact_name: None,
            email: None,
            phone: None,
            active,
            party_kind: None,
            party_id: None,
            inserted_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn assign_forwarder_uses_one_form_with_hidden_notice_id_and_combobox() {
        let notice = sample_notice(DeliveryStatus::Submitted, None);
        let forwarders = vec![
            sample_forwarder(5, "FWD-A", "Alpha Freight", true),
            sample_forwarder(6, "FWD-B", "Beta Logistics", true),
        ];
        let html = selected_card(
            Some(&notice),
            &forwarders,
            false,
            true,
            Some("Choose a forwarder."),
        )
        .unwrap();
        let text = html.as_str();
        assert!(text.contains(r#"id="notice-assign-form-17""#));
        assert!(text.contains(r#"data-event="assign_forwarder""#));
        assert!(text.contains(r#"name="notice_id""#));
        assert!(text.contains(r#"value="17""#));
        assert!(text.contains(r#"name="forwarder_id""#));
        assert!(text.contains(r#"id="notice-assign""#));
        assert!(text.contains(r#"type="submit""#));
        assert!(text.contains("Choose a forwarder."));
        assert!(!text.contains(r#"data-event="assign_forwarder" name="notice_id""#));
    }

    #[test]
    fn assign_forwarder_hides_without_manage_or_on_terminal_notice() {
        let forwarders = vec![sample_forwarder(5, "FWD-A", "Alpha Freight", true)];
        let submitted = sample_notice(DeliveryStatus::Submitted, None);
        let without_manage =
            selected_card(Some(&submitted), &forwarders, true, false, None).unwrap();
        assert!(!without_manage.as_str().contains("notice-assign-form"));

        for status in [DeliveryStatus::Cancelled, DeliveryStatus::Rejected] {
            let notice = sample_notice(status, Some(5));
            let html = selected_card(Some(&notice), &forwarders, false, true, None).unwrap();
            assert!(!html.as_str().contains("notice-assign-form"));
            assert!(html.as_str().contains("Swift Freight"));
        }
    }
}
