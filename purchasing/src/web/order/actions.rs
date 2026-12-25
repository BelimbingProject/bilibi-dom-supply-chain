//! The buttons and forms an order offers its reader in its current status.
use super::super::order_panels::{ActionForm, Actions};
use super::super::orders::label;
use super::super::render;
use super::{Action, OrderPage};
use crate::{Order, OrderStatus};
use bilibi_database::Result;
use bilibi_ui::{Button, ButtonVariant, Field, Html, InputKind};

impl OrderPage {
    pub(super) fn actions(&self, o: &Order) -> Result<Html> {
        let button = |id: &str, label: &str, action: Action| {
            render(&Button {
                id,
                button_type: "button",
                event: "transition",
                name: "action",
                value: action.key(),
                body: Html::text(label),
                ..Button::default()
            })
        };
        let mut buttons = vec![];
        let mut forms = vec![];
        if self.can_manage
            && !o.opening
            && matches!(o.status, OrderStatus::Approved | OrderStatus::Sent)
        {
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
                    reason: {
                        let field = Field::named("reason")
                            .id(format!("{id}-reason"))
                            .aria_label(reason_label)
                            .placeholder("Reason")
                            .attr("maxlength", "500")
                            .wrapper_class("w-48");
                        if matches!(action, Action::Approve) {
                            field
                        } else {
                            field.required()
                        }
                    },
                    button: render(&Button {
                        button_type: "submit",
                        variant: match action {
                            Action::Approve => ButtonVariant::Primary,
                            Action::Cancel => ButtonVariant::Danger,
                            _ => ButtonVariant::Secondary,
                        },
                        body: Html::text(label),
                        ..Button::default()
                    })?,
                });
                Ok(())
            };
        if self.can_manage && o.status == OrderStatus::Draft {
            buttons.push(button(
                "order-submit",
                "Submit for approval",
                Action::Submit,
            )?);
        }
        let deciding = self.can_approve && o.status == OrderStatus::Submitted;
        let own = deciding && o.submitted_by_user_id == Some(self.reader);
        if deciding {
            if !own {
                add("order-decide", "Approve", Action::Approve, "Reason")?;
            }
            if o.amendment_count == 0 {
                add("order-return", "Return to draft", Action::Return, "Reason")?;
            }
        }
        if self.can_manage && o.status == OrderStatus::Approved {
            buttons.push(button("order-send", "Mark as sent", Action::Send)?);
        }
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
        if self.can_manage && !final_status {
            add(
                "order-cancel",
                "Cancel order",
                Action::Cancel,
                "Cancellation reason",
            )?;
        }
        render(&Actions {
            buttons,
            forms,
            final_status: final_status.then(|| label(o.status.as_str()).to_lowercase()),
            forbidden: !self.can_manage && !self.can_approve && !final_status,
        })
    }
}
