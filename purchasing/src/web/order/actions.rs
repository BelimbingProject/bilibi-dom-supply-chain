//! The detail facts, buttons and forms an order offers its reader.
use super::super::lists::{sort, TwoLineCell};
use super::super::order_panels::{ActionForm, Actions};
use super::super::orders::{label, supplier};
use super::super::render;
use super::{Action, AmendmentCell, LineDescription, OrderPage};
use crate::{Order, OrderStatus};
use bilibi_database::{Error, Result};
use bilibi_ui::{
    Button, ButtonVariant, EmptyState, Fact, Facts, Field, FlexRow, Html, InputKind, RecordLink,
    RowMode,
};

impl OrderPage {
    pub(super) fn facts(&self, o: &Order) -> Result<Html> {
        let money = |v| {
            let amount = bilibi_locale::money(v, o.minor_units);
            format!("{} {amount}", o.currency_code)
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
                        "Deliver to",
                        Html::text(o.deliver_to.as_deref().unwrap_or("—")),
                    ),
                    (
                        "Next due",
                        super::super::lists::next_due(&self.display, o, self.today)?,
                    ),
                    (
                        "From request",
                        match (o.purchase_request_id, o.purchase_request_number) {
                            (Some(id), Some(number)) if self.can_view_requests => {
                                render(&RecordLink {
                                    workspace: false,
                                    kind: crate::MODULE,
                                    record_id: &id.to_string(),
                                    href: &super::super::request::address(id),
                                    class: "text-link hover:underline",
                                    body: Html::text(&format!("PR #{number}")),
                                })?
                            }
                            _ => Html::text("—"),
                        },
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

    pub(super) fn submit_button(&self, order: &Order) -> Result<Html> {
        use crate::order_approval::Submission;
        if !self.can_manage || !Self::submittable(order) {
            return Ok(Html::EMPTY);
        }
        let label = match self.policy {
            Some(Submission::Direct)
                if order.status == OrderStatus::Submitted
                    && order.approval_request_id.is_none() =>
            {
                return Ok(Html::EMPTY)
            }
            Some(Submission::Direct) => "Confirm order",
            Some(Submission::Ask) if order.confirmation_requested => {
                return Ok(Html::text("Waiting for confirmation"))
            }
            Some(Submission::Ask | Submission::Workflow(_)) => "Send for approval",
            None => return Ok(Html::EMPTY),
        };
        render(&Button {
            id: "order-submit",
            event: "transition",
            name: "action",
            value: "submit",
            variant: ButtonVariant::Primary,
            body: Html::text(label),
            ..Button::default()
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
        if self.can_manage && !o.opening && o.status == OrderStatus::Draft {
            buttons.push(render(&Button {
                id: "order-edit",
                button_type: "button",
                variant: if o.lines.is_empty() {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Secondary
                },
                event: "edit_open",
                body: Html::text("Edit draft"),
                ..Button::default()
            })?);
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
        let mut receiving_note = None;
        if !o.opening && matches!(o.status, OrderStatus::Sent | OrderStatus::PartiallyReceived) {
            if self.can_receive {
                let href = format!("/supply-chain/receive?order={}", o.id);
                buttons.insert(
                    0,
                    render(&Button {
                        id: "order-receive-goods",
                        href: &href,
                        variant: ButtonVariant::Primary,
                        body: Html::text("Receive goods"),
                        ..Button::default()
                    })?,
                );
            } else {
                receiving_note = Some("Receiving records the goods for this order.");
            }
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
        if self.can_cancel && !final_status && !o.approval_pending {
            add(
                "order-cancel",
                "Cancel order",
                Action::Cancel,
                "Cancellation reason",
            )?;
        }
        let forbidden = !self.can_manage && !self.can_approve && !final_status;
        let show_row = !buttons.is_empty() || !forms.is_empty() || final_status || forbidden;
        if !show_row && receiving_note.is_none() {
            return Ok(Html::EMPTY);
        }
        render(&Actions {
            contact,
            receiving_note,
            buttons,
            forms,
            final_status: final_status.then(|| label(o.status.as_str()).to_lowercase()),
            forbidden,
            show_row,
        })
    }

    pub(super) async fn amend_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &bilibi_tenancy::Scope,
        credential: &str,
        payload: &serde_json::Value,
    ) -> Result<()> {
        self.grant(db, scope).await?;
        let kind = super::super::text(payload, "type");
        if !self.can_manage {
            self.amendment = None;
            self.flash.forbidden("change purchase orders");
        } else if kind == "amend_cancel" {
            self.amendment = None;
        } else if kind == "amend_open" {
            self.pending = None;
            self.draft_edit = None;
            if let Some(o) = &self.order {
                let company = o.company_id;
                let taxes = self
                    .core
                    .purchasing
                    .list_tax_codes(db, scope, company, false)
                    .await?;
                self.amendment = Some(super::super::order_amend::Editor::new(company, o, taxes));
            }
        } else if let Some(editor) = &mut self.amendment {
            if editor
                .event(db, &self.core, scope, credential, payload)
                .await?
            {
                self.amendment = None;
                if self
                    .order
                    .as_ref()
                    .is_some_and(|order| order.status == OrderStatus::Sent)
                {
                    self.flash
                        .success("Tell the supplier about the changes to this order.");
                } else {
                    self.flash.success("Order amended.");
                }
            }
        }
        Ok(())
    }

    pub(super) fn lines_table(&self, o: &Order) -> Result<Html> {
        let compact = self.lines.columns.mode() == RowMode::Compact;
        let mut lines: Vec<_> = o.lines.iter().collect();
        sort(&mut lines, &self.lines.list, |a, b, c| match c {
            "description" => a.description.cmp(&b.description),
            "quantity" => a.quantity.cmp(&b.quantity),
            "price" => a.unit_price.cmp(&b.unit_price),
            "tax" => a.tax_rate.cmp(&b.tax_rate),
            "total" => a.line_total.cmp(&b.line_total),
            "received" => a.received_quantity.cmp(&b.received_quantity),
            "requested_on" => a.requested_on.cmp(&b.requested_on),
            "confirmed_on" => a.confirmed_on.cmp(&b.confirmed_on),
            _ => a.line_number.cmp(&b.line_number),
        });
        // Undated lines stay last in both directions.
        match self.lines.list.sort_by.as_deref() {
            Some("requested_on") => lines.sort_by_key(|l| l.requested_on.is_none()),
            Some("confirmed_on") => lines.sort_by_key(|l| l.confirmed_on.is_none()),
            _ => {}
        }
        let rows = lines
            .into_iter()
            .map(|l| {
                Ok(FlexRow::new(l.id.to_string())
                    .slot("number", Html::text(&l.line_number.to_string()))
                    .slot(
                        "description",
                        render(&LineDescription {
                            description: render(&TwoLineCell {
                                first: &l.description,
                                second: l.external_item_ref.as_deref().filter(|_| !compact),
                            })?,
                            dates: [
                                ("Requested", &l.requested_on),
                                ("Confirmed", &l.confirmed_on),
                            ]
                            .into_iter()
                            .filter_map(|(label, day)| {
                                day.as_deref().map(|iso| {
                                    format!(
                                        "{label} {}",
                                        super::super::format_date(&self.display, iso)
                                    )
                                })
                            })
                            .collect::<Vec<_>>()
                            .join(" · "),
                        })?,
                    )
                    .slot("quantity", {
                        let billed = (!l.already_billed_quantity.is_zero()).then(|| {
                            format!(
                                "{} already billed",
                                bilibi_locale::quantity(l.already_billed_quantity)
                            )
                        });
                        render(&TwoLineCell {
                            first: &format!("{} {}", bilibi_locale::quantity(l.quantity), l.unit),
                            second: billed.as_deref().filter(|_| !compact),
                        })?
                    })
                    .cell(
                        "requested_on",
                        super::super::date_cell(&self.display, l.requested_on.as_deref()),
                    )
                    .cell(
                        "confirmed_on",
                        super::super::date_cell(&self.display, l.confirmed_on.as_deref()),
                    )
                    .slot(
                        "price",
                        Html::text(&format!(
                            "{} {}",
                            o.currency_code,
                            super::super::format_price(l.unit_price)
                        )),
                    )
                    .slot(
                        "tax",
                        Html::text(&l.tax_rate.map_or("—".into(), bilibi_locale::quantity)),
                    )
                    .slot(
                        "total",
                        Html::text(&format!(
                            "{} {}",
                            o.currency_code,
                            bilibi_locale::money(l.line_total, o.minor_units)
                        )),
                    )
                    .slot(
                        "received",
                        Html::text(&bilibi_locale::quantity(l.received_quantity)),
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut empty = EmptyState::missing(
            "No lines",
            if !o.opening && o.status == OrderStatus::Draft {
                "Add at least one line before sending this order."
            } else {
                ""
            },
        );
        if self.can_manage && !o.opening && o.status == OrderStatus::Draft {
            empty = empty.action(render(&Button {
                id: "order-lines-edit",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "edit_open",
                body: Html::text("Add lines"),
                ..Button::default()
            })?);
        }
        self.lines.table("Order lines", rows, empty)
    }

    pub(super) fn history_timeline(&self, o: &Order) -> Result<Html> {
        use bilibi_ui::history::{Change, Circle, Details, Event, History, Person};
        let actor = |u, imp| super::super::actor_label(&self.actors, u, imp);
        let events = o
            .events
            .iter()
            .map(|e| {
                let at = jiff::Timestamp::try_from(e.occurred_at).map_err(|_| Error::Internal)?;
                let status = label(e.to_status.as_str());
                let mut event = Event::new(format!("order-event-{}", e.id), at, status.clone());
                event.circle = match (e.from_status, e.to_status) {
                    (None, _) => Circle::Created,
                    (_, OrderStatus::Cancelled) => Circle::Rejected,
                    (
                        _,
                        OrderStatus::Approved
                        | OrderStatus::Sent
                        | OrderStatus::PartiallyReceived
                        | OrderStatus::Closed,
                    ) => Circle::Done,
                    _ => Circle::Neutral,
                };
                event.person = Person::named(actor(e.actor_user_id, e.actor_impersonator_id));
                if let Some(from) = e.from_status {
                    if from != e.to_status {
                        event.changes.push(Change {
                            field: "Status".into(),
                            from: label(from.as_str()),
                            to: status,
                        });
                    }
                }
                event.comment = e.reason.clone();
                event.details = Some(Details {
                    id: e.id.to_string(),
                    facts: Vec::new(),
                });
                Ok(event)
            })
            .collect::<Result<Vec<_>>>()?;
        let count = events.len();
        History::new(
            "order-events",
            "Status history",
            events,
            &self.display.timezone,
            self.display.mode.as_str(),
        )
        .empty(EmptyState::missing(
            "No status changes",
            "Status changes appear here.",
        ))
        .expandable_card("order-history", "status change", count)
        .map_err(|_| Error::Internal)
    }

    pub(super) fn amendments_table(&self, o: &Order) -> Result<Html> {
        if o.amendments.is_empty() {
            return Ok(Html::EMPTY);
        }
        let actor = |u, imp| super::super::actor_label(&self.actors, u, imp);
        let mut amendments: Vec<_> = o.amendments.iter().collect();
        sort(&mut amendments, &self.amendments.list, |a, b, c| match c {
            "actor" => actor(a.amended_by_user_id, a.amended_by_impersonator_id)
                .cmp(&actor(b.amended_by_user_id, b.amended_by_impersonator_id)),
            "at" => a.occurred_at.cmp(&b.occurred_at),
            "reason" => a.reason.cmp(&b.reason),
            _ => a.amendment_number.cmp(&b.amendment_number),
        });
        let rows = amendments
            .into_iter()
            .map(|a| {
                Ok(FlexRow::new(format!("order-amendment-{}", a.id))
                    .slot(
                        "number",
                        Html::text(&format!("Amendment {}", a.amendment_number)),
                    )
                    .slot(
                        "actor",
                        Html::text(&actor(a.amended_by_user_id, a.amended_by_impersonator_id)),
                    )
                    .slot(
                        "at",
                        self.instant(format!("order-amendment-at-{}", a.id), a.occurred_at)?,
                    )
                    .slot(
                        "reason",
                        render(&AmendmentCell {
                            reason: &a.reason,
                            added: a.lines.len(),
                            replaced: a.superseded_line_ids.len(),
                            compact: self.amendments.columns.mode() == RowMode::Compact,
                        })?,
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        self.amendments.table(
            "Amendments",
            rows,
            EmptyState::missing("No amendments", "Recorded amendments appear here."),
        )
    }
}
