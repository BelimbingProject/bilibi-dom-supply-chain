//! Detail-page facts, actions, confirmation dialog, order lines and history
//! tables for a transfer order.
use super::lists::{sort, Grid};
use super::{actor_label, badge, format_date, label, render};
use crate::{TransferOrder, TransferStatus};
use askama::Template;
use bilibi_database::Result;
use bilibi_datetime::{DisplayContext, Format, Precision, Rendered};
use bilibi_ui::{
    Button, ButtonVariant, ConfirmDialog, EmptyState, Fact, Facts, Field, FlexRow, Html, InputKind,
};
use rust_decimal::Decimal;
use std::{collections::HashMap, time::SystemTime};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Cancel,
    Close,
}

impl Action {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "cancel" => Self::Cancel,
            "close" => Self::Close,
            _ => return None,
        })
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Close => "close",
        }
    }
}

pub(super) struct PendingConfirm {
    pub action: Action,
    pub reason: String,
    pub revision: i32,
}

#[derive(Template)]
#[template(path = "order_actions.html")]
struct Actions {
    buttons: Vec<Html>,
    forms: Vec<ActionForm>,
    final_status: Option<String>,
    forbidden: bool,
}

struct ActionForm {
    id: &'static str,
    action: Field,
    reason: Field,
    button: Html,
}

#[derive(Template)]
#[template(path = "instant.html")]
struct Instant {
    id: String,
    value: Rendered,
}

pub(super) fn render_actions(
    o: &TransferOrder,
    can_manage: bool,
    can_ship: bool,
    can_receive: bool,
) -> Result<Html> {
    let mut buttons = Vec::new();
    let mut forms = Vec::new();
    let unshipped: Decimal = o.lines.iter().map(|l| l.unshipped_quantity()).sum();
    let in_transit: Decimal = o.lines.iter().map(|l| l.in_transit_quantity()).sum();
    if can_manage && o.status == TransferStatus::Draft {
        buttons.push(render(&Button {
            id: "order-edit",
            button_type: "button",
            event: "open_edit",
            body: Html::text("Edit draft"),
            ..Button::default()
        })?);
    }
    if can_ship && o.status.can_ship() && unshipped > Decimal::ZERO {
        buttons.push(render(&Button {
            id: "order-ship",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "open_ship",
            body: Html::text("Ship goods"),
            ..Button::default()
        })?);
    }
    if can_receive && o.status.can_receive() && in_transit > Decimal::ZERO {
        buttons.push(render(&Button {
            id: "order-receive",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "open_receive",
            body: Html::text("Receive goods"),
            ..Button::default()
        })?);
    }
    let mut add_form =
        |id: &'static str, title: &str, action: Action, prompt: &str| -> Result<()> {
            forms.push(ActionForm {
                id,
                action: Field::named("action")
                    .kind(InputKind::Hidden)
                    .value(action.key()),
                reason: Field::named("reason")
                    .id(format!("{id}-reason"))
                    .label(prompt)
                    .required()
                    .wrapper_class("mb-0"),
                button: render(&Button {
                    id,
                    button_type: "submit",
                    variant: ButtonVariant::Danger,
                    body: Html::text(title),
                    ..Button::default()
                })?,
            });
            Ok(())
        };
    if can_manage && o.status.can_cancel() {
        add_form(
            "order-cancel",
            "Cancel order",
            Action::Cancel,
            "Cancellation reason",
        )?;
    }
    if can_manage && o.status.can_close() {
        add_form(
            "order-close",
            "Close transfer",
            Action::Close,
            "Close reason",
        )?;
    }
    let final_status = o
        .status
        .is_terminal()
        .then(|| label(o.status.as_str()).to_lowercase());
    let forbidden = !o.status.is_terminal() && buttons.is_empty() && forms.is_empty();
    render(&Actions {
        buttons,
        forms,
        final_status,
        forbidden,
    })
}

pub(super) fn render_dialog(o: &TransferOrder, pending: Option<&PendingConfirm>) -> Result<Html> {
    let Some(pending) = pending else {
        return Ok(Html::EMPTY);
    };
    let in_transit: Decimal = o.lines.iter().map(|l| l.in_transit_quantity()).sum();
    let (consequence, detail, confirm, working) = match pending.action {
        Action::Cancel => (
            format!(
                "Draft transfer order #{} will be cancelled.",
                o.transfer_number
            ),
            "It keeps its number and history and can never be shipped. This cannot be undone."
                .to_owned(),
            "Cancel order",
            "Cancelling…",
        ),
        Action::Close => (
            format!("Transfer order #{} will be closed.", o.transfer_number),
            if in_transit > Decimal::ZERO {
                format!(
                    "Remaining in-transit quantity ({}) will be posted as transit variance so nothing remains in transit. This cannot be undone.",
                    bilibi_locale::quantity(in_transit)
                )
            } else {
                "Any unshipped quantity will stop here. This cannot be undone.".to_owned()
            },
            "Close transfer",
            "Closing…",
        ),
    };
    render(&ConfirmDialog {
        id: "transfer-order-confirm",
        consequence: &consequence,
        detail: &detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}

fn instant(display: &DisplayContext, id: impl Into<String>, at: SystemTime) -> Result<Html> {
    let ts = jiff::Timestamp::try_from(at).map_err(|_| bilibi_database::Error::Internal)?;
    render(&Instant {
        id: id.into(),
        value: display.render(ts, Format::DateTime, Precision::Second),
    })
}

pub(super) fn render_facts(display: &DisplayContext, o: &TransferOrder) -> Result<Html> {
    let mut items = vec![
        Fact {
            title: "Source location",
            id: "fact-source",
            value: Html::text(&o.source_location_code),
        },
        Fact {
            title: "In-transit location",
            id: "fact-in-transit",
            value: Html::text(
                o.in_transit_location_code
                    .as_deref()
                    .unwrap_or("Company default on ship"),
            ),
        },
        Fact {
            title: "Destination location",
            id: "fact-destination",
            value: Html::text(&o.destination_location_code),
        },
        Fact {
            title: "Expected ship date",
            id: "fact-expected-ship",
            value: Html::text(
                &o.expected_ship_on
                    .as_deref()
                    .map(|d| format_date(display, d))
                    .unwrap_or_else(|| "—".into()),
            ),
        },
        Fact {
            title: "Expected receive date",
            id: "fact-expected-receive",
            value: Html::text(
                &o.expected_receive_on
                    .as_deref()
                    .map(|d| format_date(display, d))
                    .unwrap_or_else(|| "—".into()),
            ),
        },
        Fact {
            title: "Reference",
            id: "fact-reference",
            value: Html::text(o.reference.as_deref().unwrap_or("—")),
        },
    ];
    if let Some(notes) = &o.notes {
        items.push(Fact {
            title: "Notes",
            id: "fact-notes",
            value: Html::text(notes),
        });
    }
    if let Some(reason) = &o.close_reason {
        items.push(Fact {
            title: "Close reason",
            id: "fact-close-reason",
            value: Html::text(reason),
        });
    }
    if let Some(reason) = &o.cancel_reason {
        items.push(Fact {
            title: "Cancel reason",
            id: "fact-cancel-reason",
            value: Html::text(reason),
        });
    }
    render(&Facts {
        id: "transfer-order-facts",
        items,
    })
}

pub(super) fn render_lines_table(grid: &Grid, o: &TransferOrder) -> Result<Html> {
    let mut lines: Vec<_> = o.lines.iter().collect();
    sort(&mut lines, &grid.list, |a, b, col| match col {
        "item" => a.item_ref.cmp(&b.item_ref),
        "description" => a.description.cmp(&b.description),
        "unit" => a.unit.cmp(&b.unit),
        "ordered" => a.ordered_quantity.cmp(&b.ordered_quantity),
        "shipped" => a.shipped_quantity.cmp(&b.shipped_quantity),
        "received" => a.received_quantity.cmp(&b.received_quantity),
        "in_transit" => a.in_transit_quantity().cmp(&b.in_transit_quantity()),
        "variance" => a
            .transit_variance_quantity
            .cmp(&b.transit_variance_quantity),
        _ => a.line_number.cmp(&b.line_number),
    });
    let line_rows = lines
        .into_iter()
        .map(|l| {
            Ok(FlexRow::new(l.id.to_string())
                .slot("number", Html::text(&l.line_number.to_string()))
                .slot("item", Html::text(&l.item_ref))
                .slot(
                    "description",
                    Html::text(l.description.as_deref().unwrap_or("—")),
                )
                .slot("unit", Html::text(&l.unit))
                .slot(
                    "ordered",
                    Html::text(&bilibi_locale::quantity(l.ordered_quantity)),
                )
                .slot(
                    "shipped",
                    Html::text(&bilibi_locale::quantity(l.shipped_quantity)),
                )
                .slot(
                    "received",
                    Html::text(&bilibi_locale::quantity(l.received_quantity)),
                )
                .slot(
                    "in_transit",
                    Html::text(&bilibi_locale::quantity(l.in_transit_quantity())),
                )
                .slot(
                    "variance",
                    Html::text(&bilibi_locale::quantity(l.transit_variance_quantity)),
                ))
        })
        .collect::<Result<Vec<_>>>()?;
    grid.table(
        "Order lines",
        line_rows,
        EmptyState::missing("No lines", "This transfer order has no lines."),
    )
}

pub(super) fn render_history_table(
    grid: &Grid,
    display: &DisplayContext,
    o: &TransferOrder,
    actors: &HashMap<i64, String>,
) -> Result<Html> {
    let mut events: Vec<_> = o.events.iter().collect();
    sort(&mut events, &grid.list, |a, b, col| match col {
        "status" => a.to_status.as_str().cmp(b.to_status.as_str()),
        "from" => a
            .from_status
            .map_or("", TransferStatus::as_str)
            .cmp(b.from_status.map_or("", TransferStatus::as_str)),
        "actor" => actor_label(actors, a.actor_user_id, a.actor_impersonator_id).cmp(&actor_label(
            actors,
            b.actor_user_id,
            b.actor_impersonator_id,
        )),
        "reason" => a.reason.cmp(&b.reason),
        _ => a.id.cmp(&b.id),
    });
    let history_rows = events
        .into_iter()
        .map(|e| {
            let by = actor_label(actors, e.actor_user_id, e.actor_impersonator_id);
            Ok(FlexRow::new(e.id.to_string())
                .slot(
                    "at",
                    instant(display, format!("order-event-{}", e.id), e.occurred_at)?,
                )
                .slot("status", badge(e.to_status)?)
                .slot(
                    "from",
                    match e.from_status {
                        Some(s) => badge(s)?,
                        None => Html::text("—"),
                    },
                )
                .slot("actor", Html::text(&by))
                .slot("reason", Html::text(e.reason.as_deref().unwrap_or("—"))))
        })
        .collect::<Result<Vec<_>>>()?;
    grid.table(
        "Status history",
        history_rows,
        EmptyState::missing("No status changes", "Status transitions appear here."),
    )
}
