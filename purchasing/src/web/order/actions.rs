//! The detail facts, buttons and forms an order offers its reader.
use super::super::order_panels::{ActionForm, Actions};
use super::super::orders::{label, supplier};
use super::super::render;
use super::{Action, OrderPage};
use crate::{Order, OrderStatus};
use bilibi_database::{Error, Result};
use bilibi_ui::{Button, ButtonVariant, Fact, Facts, Field, Html, InputKind, RecordLink};

impl OrderPage {
    pub(super) fn facts(&self, o: &Order) -> Result<Html> {
        let money = |v| {
            let amount = bilibi_locale::money(v, o.minor_units);
            format!("{amount} {}", o.currency_code)
        };
        let charges_line = if o.charges.is_empty() {
            "—".into()
        } else {
            o.charges
                .iter()
                .map(|c| {
                    format!(
                        "{} ({} {}, by {})",
                        c.description,
                        c.currency_code,
                        bilibi_locale::money(c.amount, c.minor_units),
                        c.allocation_method.as_str()
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        let actor = |u, imp| super::super::actor_label(&self.actors, u, imp);
        let approval_fact = if o.approval_pending {
            o.approval_request_id
                .map(|aid| {
                    Ok::<_, Error>((
                        "Approval",
                        render(&RecordLink {
                            workspace: false,
                            kind: "base/workflow",
                            record_id: &aid.to_string(),
                            href: &format!("/workflow/approvals/{aid}"),
                            class: "text-link hover:underline",
                            body: Html::text("Waiting for approval"),
                        })?,
                    ))
                })
                .transpose()?
        } else if !o.opening
            && matches!(
                o.status,
                OrderStatus::Approved
                    | OrderStatus::Sent
                    | OrderStatus::PartiallyReceived
                    | OrderStatus::Closed
            )
        {
            if let Some(approver) = o.approved_by_user_id {
                Some(("Approved by", Html::text(&actor(approver, None))))
            } else {
                o.submitted_by_user_id
                    .map(|confirmer| ("Confirmed by", Html::text(&actor(confirmer, None))))
            }
        } else {
            None
        };
        let opening = o
            .opening_reference
            .as_deref()
            .map(|reference| ("Opening reference", Html::text(reference)));
        render(&Facts {
            id: "order-facts",
            // First, beside the button it is about, also on a phone.
            items: self
                .email
                .label()
                .map(|label| ("Email", Html::text(label)))
                .into_iter()
                .chain([
                    ("Supplier", Html::text(supplier(o))),
                    (
                        "Supplier reference",
                        Html::text(o.reference.as_deref().unwrap_or("—")),
                    ),
                    (
                        "Expected delivery",
                        Html::text(&o.expected_on.as_deref().map_or("—".to_owned(), |iso| {
                            super::super::format_date(&self.display, iso)
                        })),
                    ),
                    (
                        "Next due",
                        super::super::lists::next_due(&self.display, o, self.today)?,
                    ),
                    (
                        "From request",
                        Html::text(
                            &o.purchase_request_number
                                .map_or("—".into(), |v| format!("PR #{v}")),
                        ),
                    ),
                    ("Subtotal", Html::text(&money(o.subtotal))),
                    ("Tax", Html::text(&money(o.tax_total))),
                    ("Total", Html::text(&money(o.total))),
                    ("Expected charges", Html::text(&charges_line)),
                    ("Amendments", Html::text(&o.amendment_count.to_string())),
                    ("Notes", Html::text(o.notes.as_deref().unwrap_or("—"))),
                    ("Custom fields", Html::text(&self.custom_line)),
                ])
                .chain(approval_fact)
                .chain(opening)
                .map(|(title, value)| Fact {
                    title,
                    value,
                    ..Fact::default()
                })
                .collect(),
        })
    }

    pub(super) fn actions(&self, o: &Order) -> Result<Html> {
        let button = |id: &str, label: &str, action: Action, variant: ButtonVariant| {
            render(&Button {
                id,
                button_type: "button",
                variant,
                event: "transition",
                name: "action",
                value: action.key(),
                body: Html::text(label),
                ..Button::default()
            })
        };
        let mut buttons = vec![];
        let mut forms = vec![];
        if self.can_manage && Self::submittable(o) {
            if let Some(policy) = self.policy {
                let requires_approval = policy != 0;
                let pre_upgrade_without_rule = o.status == OrderStatus::Submitted
                    && o.approval_request_id.is_none()
                    && !requires_approval;
                if !pre_upgrade_without_rule {
                    buttons.push(button(
                        "order-submit",
                        if requires_approval {
                            "Send for approval"
                        } else {
                            "Confirm order"
                        },
                        Action::Submit { requires_approval },
                        ButtonVariant::Primary,
                    )?);
                }
            }
        }
        let mut contact = None;
        if self.can_manage && o.status == OrderStatus::Approved && !self.email.pending {
            match crate::order_email::recipient(o) {
                Ok(_) => {} // Primary action lives in the header.
                Err(crate::Refusal::SupplierEmail) if self.can_manage_suppliers => {
                    contact = Some((
                        Field::named("email")
                            .id("supplier-email")
                            .wrapper_class("min-w-0")
                            .label("Supplier email")
                            .kind(InputKind::Email)
                            .required()
                            .attr("maxlength", "255"),
                        render(&Button {
                            button_type: "submit",
                            body: Html::text("Save and email supplier"),
                            ..Button::default()
                        })?,
                    ));
                }
                Err(crate::Refusal::SupplierEmail) => buttons.push(Html::text(
                    "Ask a purchasing manager to add the supplier’s email.",
                )),
                Err(_) => buttons.push(Html::text(
                    "Activate the supplier in Suppliers to email this order.",
                )),
            }
            buttons.push(button(
                "order-send",
                "Mark as sent",
                Action::Send,
                ButtonVariant::Secondary,
            )?);
        }
        let amendable = !o.opening
            && !o.approval_pending
            && (matches!(o.status, OrderStatus::Approved | OrderStatus::Sent)
                || (o.status == OrderStatus::Submitted
                    && o.amendment_count > 0
                    && o.approval_request_id.is_some()));
        if self.can_manage && amendable {
            buttons.push(render(&Button {
                id: "order-amend",
                event: "amend_open",
                body: Html::text("Amend"),
                ..Button::default()
            })?);
        }
        let mut add =
            |id: &'static str, label: &str, action: Action, reason_label: &str| -> Result<()> {
                forms.push(ActionForm {
                    id,
                    action: Field::named("action")
                        .id(format!("{id}-action"))
                        .kind(InputKind::Hidden)
                        .value(action.key()),
                    reason: Field::named("reason")
                        .id(format!("{id}-reason"))
                        .aria_label(reason_label)
                        .placeholder("Reason")
                        .attr("maxlength", "500")
                        .wrapper_class("w-48")
                        .required(),
                    button: render(&Button {
                        button_type: "submit",
                        variant: match action {
                            Action::Cancel => ButtonVariant::Danger,
                            _ => ButtonVariant::Secondary,
                        },
                        body: Html::text(label),
                        ..Button::default()
                    })?,
                });
                Ok(())
            };
        if self.can_manage && matches!(o.status, OrderStatus::Sent | OrderStatus::PartiallyReceived)
        {
            add("order-close", "Close", Action::Close, "Closing reason")?;
        }
        if self.can_manage
            && !o.opening
            && matches!(
                o.status,
                OrderStatus::PartiallyReceived | OrderStatus::Closed
            )
        {
            buttons.push(super::super::returns::return_goods_button(o.id)?);
        }
        let final_status = matches!(o.status, OrderStatus::Closed | OrderStatus::Cancelled);
        if self.can_cancel && !final_status && !o.approval_pending {
            add(
                "order-cancel",
                "Cancel order",
                Action::Cancel,
                "Cancellation reason",
            )?;
        }
        let forbidden = !self.can_manage && !self.can_approve && !final_status;
        if buttons.is_empty() && forms.is_empty() && !final_status && !forbidden {
            return Ok(Html::EMPTY);
        }
        render(&Actions {
            contact,
            buttons,
            forms,
            final_status: final_status.then(|| label(o.status.as_str()).to_lowercase()),
            forbidden,
        })
    }
}
