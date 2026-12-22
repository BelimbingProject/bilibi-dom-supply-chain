//! `/supply-chain/landed-costs/{id}`: one landed cost with its charges,
//! per-line allocations, history, and confirmed Post, Cancel and Reverse
//! actions.
use super::lists::{sort, Grid};
use super::{capabilities, company_id, label, render, text, Core, Flash};
use crate::contributions::{LANDED_COSTS_PATH, RECEIPTS_PATH};
use crate::{LandedCost, LandedCostKind, LandedCostStatus, MANAGE_RECEIPTS, POST_RECEIPTS};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Badge, BadgeKind, Button, ButtonVariant, ConfirmDialog, EmptyState, Fact,
    Facts, Field, FlashMap, FlexRow, Html, InputKind, StatusKind,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

const DENIED: &str = "You do not have permission to change landed costs.";

#[derive(Clone, Copy)]
enum Action {
    Post,
    Cancel,
    Reverse,
}
impl Action {
    fn parse(v: &str) -> Option<Self> {
        match v {
            "post" => Some(Self::Post),
            "cancel" => Some(Self::Cancel),
            "reverse" => Some(Self::Reverse),
            _ => None,
        }
    }
    fn permitted(self, manage: bool, post: bool) -> bool {
        match self {
            Self::Cancel => manage,
            Self::Post | Self::Reverse => post,
        }
    }
}

struct Pending {
    action: Action,
    reason: String,
}

struct ActionForm {
    id: &'static str,
    action: Field,
    reason: Field,
    button: Html,
}

#[derive(Template)]
#[template(path = "landed_cost.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    landed_cost: Option<&'a LandedCost>,
    status_line: Html,
    back: Html,
    facts: Html,
    charges: Html,
    allocations: Html,
    post_btn: Html,
    action_forms: Vec<ActionForm>,
    final_note: Option<String>,
    history: Html,
    dialog: Html,
    missing: Html,
}

pub(super) struct LandedCostPage {
    core: Arc<Core>,
    id: i64,
    item: Option<LandedCost>,
    can_manage: bool,
    can_post: bool,
    pending: Option<Pending>,
    display: bilibi_datetime::DisplayContext,
    flash: Flash,
    redirect: Option<(String, String)>,
    charges: Grid,
    allocations: Grid,
    history: Grid,
}

impl LandedCostPage {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            item: None,
            can_manage: false,
            can_post: false,
            pending: None,
            display: bilibi_datetime::DisplayContext::anonymous(),
            flash: Flash::default(),
            redirect: None,
            charges: Grid::new(
                "lc-charges-table",
                "lc_charges_grid",
                "charges",
                &[
                    ("line", "#"),
                    ("description", "Description"),
                    ("type", "Type"),
                    ("source", "Charge amount"),
                    ("rate", "Rate"),
                    ("allocated", "Allocated"),
                    ("method", "Method"),
                ],
                &["source", "rate", "allocated"],
                query,
            )?,
            allocations: Grid::new(
                "lc-allocations-table",
                "lc_allocations_grid",
                "allocations",
                &[
                    ("receipt", "Receipt"),
                    ("order_line", "Order line"),
                    ("basis", "Allocation basis"),
                    ("allocated", "Allocated amount"),
                    ("delta", "Unit cost delta"),
                ],
                &["basis", "allocated", "delta"],
                query,
            )?,
            history: Grid::new(
                "lc-history-table",
                "lc_history_grid",
                "history",
                &[("from", "From"), ("to", "To"), ("reason", "Reason")],
                &[],
                query,
            )?,
        })
    }

    pub(super) fn title(&self) -> String {
        match &self.item {
            Some(lc) => format!("Landed cost #{}", lc.landed_cost_number),
            None => "Landed cost".into(),
        }
    }

    pub(super) async fn load(&mut self, db: &Db, scope: &Scope, rows_changed: bool) -> Result<()> {
        let granted = capabilities(db, scope).await?;
        self.can_manage = granted.contains(MANAGE_RECEIPTS);
        self.can_post = granted.contains(POST_RECEIPTS);
        self.display = self.core.display_context(db, scope).await?;
        if !rows_changed {
            return Ok(());
        }
        self.item = match self
            .core
            .receiving
            .get_landed_cost(db, scope, company_id(scope)?, self.id)
            .await
        {
            Ok(item) => item,
            Err(Error::Forbidden | Error::NotFound) => None,
            Err(e) => return Err(e),
        };
        if let Some(lc) = &self.item {
            self.charges.columns.load(&lc.charges, |c| c.id.to_string());
            self.allocations
                .columns
                .load(&lc.allocations, |a| a.id.to_string());
            self.history.columns.load(&lc.events, |e| e.id.to_string());
        } else {
            self.pending = None;
        }
        Ok(())
    }

    async fn run(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        pending: Pending,
    ) -> Result<()> {
        let granted = capabilities(db, scope).await?;
        if !pending.action.permitted(
            granted.contains(MANAGE_RECEIPTS),
            granted.contains(POST_RECEIPTS),
        ) {
            self.flash.error(DENIED);
            return Ok(());
        }
        let company = company_id(scope)?;
        let (contract, input, ok_msg) = match pending.action {
            Action::Post => (
                crate::agent::landed_costs::POST,
                json!({"company_id": company, "landed_cost_id": self.id}),
                "Landed cost posted and allocated onto receipt lines.",
            ),
            Action::Cancel => (
                crate::agent::landed_costs::CANCEL,
                json!({"company_id": company, "landed_cost_id": self.id, "reason": pending.reason}),
                "Landed cost cancelled.",
            ),
            Action::Reverse => (
                crate::agent::landed_costs::REVERSE,
                json!({"company_id": company, "landed_cost_id": self.id, "reason": pending.reason}),
                "Landed cost reversed.",
            ),
        };
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "confirm_landed_cost",
            contract,
            input,
        )
        .await?
        {
            Ok(saved) => {
                if matches!(pending.action, Action::Reverse) {
                    let rev_id = saved.number("id")?;
                    let rev_num = saved.number("landed_cost_number")?;
                    self.redirect = Some((
                        format!("{LANDED_COSTS_PATH}/{rev_id}"),
                        format!("Landed cost reversed as reversal {rev_num}."),
                    ));
                } else {
                    self.flash.success(ok_msg);
                }
            }
            Err(message) => self.flash.error(message),
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = render(&BackLink {
            href: LANDED_COSTS_PATH,
            title: "Back to landed costs",
            ..BackLink::default()
        })?;
        let missing = render(
            &EmptyState::missing(
                "This landed cost is not available.",
                "It may belong to another company, or the link is out of date.",
            )
            .id("landed-cost-missing")
            .action(render(&Button {
                href: LANDED_COSTS_PATH,
                body: Html::text("Back to landed costs"),
                ..Button::default()
            })?),
        )?;
        let Some(lc) = &self.item else {
            return View {
                flash: self.flash.map(),
                landed_cost: None,
                status_line: Html::EMPTY,
                back,
                facts: Html::EMPTY,
                charges: Html::EMPTY,
                allocations: Html::EMPTY,
                post_btn: Html::EMPTY,
                action_forms: Vec::new(),
                final_note: None,
                history: Html::EMPTY,
                dialog: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };

        let badge_kind = match lc.status {
            LandedCostStatus::Draft => BadgeKind::Neutral,
            LandedCostStatus::Posted => BadgeKind::Success,
            LandedCostStatus::Cancelled => BadgeKind::Danger,
        };
        let mut status_line = render(&Badge::status(badge_kind, &label(lc.status.as_str())))?;
        let kind_label = match lc.kind {
            LandedCostKind::Allocation => "Allocation",
            LandedCostKind::Reversal => "Reversal",
        };
        status_line.push(&Html::text(&format!(
            " · {kind_label} · {}",
            lc.currency_code
        )));

        let mut fact_items = vec![
            Fact {
                title: "Effective on",
                value: Html::text(&super::format_date(&self.display, &lc.effective_on)),
                ..Fact::default()
            },
            Fact {
                title: "Currency",
                value: Html::text(&lc.currency_code),
                ..Fact::default()
            },
            Fact {
                title: "Total allocated",
                value: Html::text(&if lc.status == LandedCostStatus::Posted {
                    format!(
                        "{} {}",
                        lc.currency_code,
                        bilibi_locale::money(lc.total_allocated(), lc.minor_units)
                    )
                } else {
                    "Calculated on post".into()
                }),
                ..Fact::default()
            },
            Fact {
                title: "Reference",
                value: Html::text(lc.reference.as_deref().unwrap_or("—")),
                ..Fact::default()
            },
            Fact {
                title: "Receipts",
                value: Html::text(
                    &lc.receipt_ids
                        .iter()
                        .map(|rid| format!("#{rid}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                ..Fact::default()
            },
            Fact {
                title: "Notes",
                value: Html::text(lc.notes.as_deref().unwrap_or("—")),
                ..Fact::default()
            },
        ];
        if let Some(reason) = &lc.reason {
            fact_items.push(Fact {
                title: "Reason",
                value: Html::text(reason),
                ..Fact::default()
            });
        }
        if let Some(orig_num) = lc.reverses_landed_cost_number {
            fact_items.push(Fact {
                title: "Reverses",
                value: Html::text(&format!("Landed cost #{orig_num}")),
                ..Fact::default()
            });
        }
        if let Some(rev_num) = lc.reversed_by_landed_cost_number {
            fact_items.push(Fact {
                title: "Reversed by",
                value: Html::text(&format!("Landed cost #{rev_num}")),
                ..Fact::default()
            });
        }
        let facts = render(&Facts {
            id: "landed-cost-facts",
            items: fact_items,
        })?;

        let mut charge_items: Vec<_> = lc.charges.iter().collect();
        sort(&mut charge_items, &self.charges.list, |a, b, c| match c {
            "description" => a.description.cmp(&b.description),
            "type" => a.charge_type.cmp(&b.charge_type),
            "source" => a.amount.cmp(&b.amount),
            "rate" => a.exchange_rate.cmp(&b.exchange_rate),
            "allocated" => a.allocated_amount.cmp(&b.allocated_amount),
            "method" => a
                .allocation_method
                .as_str()
                .cmp(b.allocation_method.as_str()),
            _ => a.line_number.cmp(&b.line_number),
        });
        let charge_rows = charge_items
            .into_iter()
            .map(|c| {
                FlexRow::new(c.id.to_string())
                    .slot("line", Html::text(&c.line_number.to_string()))
                    .slot("description", Html::text(&c.description))
                    .slot("type", Html::text(c.charge_type.as_deref().unwrap_or("—")))
                    .slot(
                        "source",
                        Html::text(&format!(
                            "{} {}",
                            c.currency_code,
                            bilibi_locale::money(c.amount, c.minor_units)
                        )),
                    )
                    .slot(
                        "rate",
                        Html::text(
                            &c.exchange_rate
                                .map(super::format_qty)
                                .unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .slot(
                        "allocated",
                        Html::text(
                            &c.allocated_amount
                                .map(|a| {
                                    format!(
                                        "{} {}",
                                        lc.currency_code,
                                        bilibi_locale::money(a, lc.minor_units)
                                    )
                                })
                                .unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .slot("method", Html::text(&label(c.allocation_method.as_str())))
            })
            .collect();
        let charges = self.charges.table(
            "Charges",
            charge_rows,
            EmptyState::missing("No charges", "Add at least one charge."),
        )?;

        let allocations = if lc.allocations.is_empty() {
            Html::EMPTY
        } else {
            let mut alloc_items: Vec<_> = lc.allocations.iter().collect();
            sort(
                &mut alloc_items,
                &self.allocations.list,
                |a, b, c| match c {
                    "order_line" => a.order_line_id.cmp(&b.order_line_id),
                    "basis" => a.basis_value.cmp(&b.basis_value),
                    "allocated" => a.allocated_amount.cmp(&b.allocated_amount),
                    "delta" => a.unit_cost_delta.cmp(&b.unit_cost_delta),
                    _ => a
                        .receipt_id
                        .cmp(&b.receipt_id)
                        .then_with(|| a.id.cmp(&b.id)),
                },
            );
            let alloc_rows = alloc_items
                .into_iter()
                .map(|a| {
                    let href = format!("{RECEIPTS_PATH}/{}", a.receipt_id);
                    let link = render(&Button {
                        href: &href,
                        body: Html::text(&format!("Receipt #{}", a.receipt_id)),
                        ..Button::default()
                    })?;
                    Ok(FlexRow::new(a.id.to_string())
                        .slot("receipt", link)
                        .slot("order_line", Html::text(&format!("#{}", a.order_line_id)))
                        .slot("basis", Html::text(&super::format_qty(a.basis_value)))
                        .slot(
                            "allocated",
                            Html::text(&format!(
                                "{} {}",
                                lc.currency_code,
                                bilibi_locale::money(a.allocated_amount, lc.minor_units)
                            )),
                        )
                        .slot(
                            "delta",
                            Html::text(&format!(
                                "{} {}",
                                lc.currency_code,
                                super::format_unit_cost(a.unit_cost_delta, lc.minor_units)
                            )),
                        ))
                })
                .collect::<Result<Vec<_>>>()?;
            self.allocations.table(
                "Line allocations",
                alloc_rows,
                EmptyState::missing(
                    "No allocations",
                    "Post this landed cost to compute allocations.",
                ),
            )?
        };

        let mut hist_items: Vec<_> = lc.events.iter().collect();
        sort(&mut hist_items, &self.history.list, |a, b, c| match c {
            "to" => a.to_status.as_str().cmp(b.to_status.as_str()),
            "reason" => a.reason.cmp(&b.reason),
            _ => a
                .from_status
                .map(LandedCostStatus::as_str)
                .cmp(&b.from_status.map(LandedCostStatus::as_str))
                .then_with(|| a.id.cmp(&b.id)),
        });
        let hist_rows = hist_items
            .into_iter()
            .map(|e| {
                FlexRow::new(e.id.to_string())
                    .slot(
                        "from",
                        Html::text(
                            &e.from_status
                                .map(|s| label(s.as_str()))
                                .unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .slot("to", Html::text(&label(e.to_status.as_str())))
                    .slot("reason", Html::text(e.reason.as_deref().unwrap_or("—")))
            })
            .collect();
        let history = self.history.table(
            "History",
            hist_rows,
            EmptyState::missing("No history", "Events appear as the landed cost changes."),
        )?;

        let mut post_btn = Html::EMPTY;
        let mut action_forms = Vec::new();
        let mut final_note = None;

        match lc.status {
            LandedCostStatus::Draft => {
                if self.can_post {
                    post_btn = render(&Button {
                        id: "lc-post",
                        variant: ButtonVariant::Primary,
                        button_type: "button",
                        event: "transition",
                        name: "action",
                        value: "post",
                        body: Html::text("Post landed cost"),
                        ..Button::default()
                    })?;
                }
                if self.can_manage {
                    action_forms.push(ActionForm {
                        id: "lc-cancel-form",
                        action: Field::named("action")
                            .id("lc-cancel-action")
                            .kind(InputKind::Hidden)
                            .value("cancel"),
                        reason: Field::named("reason")
                            .id("lc-cancel-reason")
                            .required()
                            .aria_label("Cancellation reason")
                            .placeholder("Reason")
                            .attr("maxlength", "500")
                            .wrapper_class("w-48"),
                        button: render(&Button {
                            id: "lc-cancel",
                            button_type: "submit",
                            body: Html::text("Cancel"),
                            ..Button::default()
                        })?,
                    });
                }
                if !self.can_post && !self.can_manage {
                    final_note = Some("You have view-only access to landed costs.".into());
                }
            }
            LandedCostStatus::Posted
                if lc.kind == LandedCostKind::Allocation
                    && lc.reversed_by_landed_cost_id.is_none() =>
            {
                if self.can_post {
                    action_forms.push(ActionForm {
                        id: "lc-reverse-form",
                        action: Field::named("action")
                            .id("lc-reverse-action")
                            .kind(InputKind::Hidden)
                            .value("reverse"),
                        reason: Field::named("reason")
                            .id("lc-reverse-reason")
                            .required()
                            .aria_label("Reversal reason")
                            .placeholder("Reason")
                            .attr("maxlength", "500")
                            .wrapper_class("w-48"),
                        button: render(&Button {
                            id: "lc-reverse",
                            variant: ButtonVariant::Danger,
                            button_type: "submit",
                            body: Html::text("Reverse"),
                            ..Button::default()
                        })?,
                    });
                } else {
                    final_note = Some("Posted landed costs can only be reversed by users with posting permission.".into());
                }
            }
            _ => {
                final_note = Some("This landed cost is final and cannot be changed.".into());
            }
        }

        let dialog = if let Some(pending) = &self.pending {
            let (consequence, detail, confirm, working) = match pending.action {
                Action::Post => (
                    "Post landed cost?",
                    "This converts charges, allocates them across received lines, and publishes landed-cost events.",
                    "Post",
                    "Posting…",
                ),
                Action::Cancel => (
                    "Cancel landed cost?",
                    "This draft landed cost will be cancelled and cannot be posted.",
                    "Cancel landed cost",
                    "Cancelling…",
                ),
                Action::Reverse => (
                    "Reverse landed cost?",
                    "This posts a reversal landed cost undoing the allocated amounts on every receipt line.",
                    "Reverse",
                    "Reversing…",
                ),
            };
            render(&ConfirmDialog {
                id: "lc-confirm",
                consequence,
                detail,
                confirm,
                working,
                confirm_event: "confirm_landed_cost",
                cancel_event: "dismiss_confirm",
            })?
        } else {
            Html::EMPTY
        };

        View {
            flash: self.flash.map(),
            landed_cost: Some(lc),
            status_line,
            back,
            facts,
            charges,
            allocations,
            post_btn,
            action_forms,
            final_note,
            history,
            dialog,
            missing,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for LandedCostPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let rows_changed = match request.input {
                LiveInput::Refresh => true,
                LiveInput::Params(q) => {
                    self.charges.params(q)?;
                    self.allocations.params(q)?;
                    self.history.params(q)?;
                    self.pending = None;
                    true
                }
                LiveInput::Event(payload) => match text(payload, "type") {
                    "clear-flash" => {
                        self.flash.clear(payload.get("key").and_then(Value::as_str));
                        false
                    }
                    "dismiss_confirm" => {
                        self.pending = None;
                        false
                    }
                    "transition" => {
                        let Some(action) = Action::parse(text(payload, "action")) else {
                            return Err(Error::Invalid);
                        };
                        let granted = capabilities(request.db, request.scope).await?;
                        if !action.permitted(
                            granted.contains(MANAGE_RECEIPTS),
                            granted.contains(POST_RECEIPTS),
                        ) {
                            self.flash.error(DENIED);
                        } else {
                            self.pending = Some(Pending {
                                action,
                                reason: text(payload, "reason").to_owned(),
                            });
                        }
                        true
                    }
                    "confirm_landed_cost" => {
                        if let Some(pending) = self.pending.take() {
                            self.run(request.db, request.scope, request.credential, pending)
                                .await?;
                        }
                        true
                    }
                    "lc_charges_grid" => {
                        self.charges.event(payload)?;
                        false
                    }
                    "lc_allocations_grid" => {
                        self.allocations.event(payload)?;
                        false
                    }
                    "lc_history_grid" => {
                        self.history.event(payload)?;
                        false
                    }
                    _ => return Err(Error::Invalid),
                },
            };
            if let Some((path, message)) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(path),
                    flash: Some((StatusKind::Success, message)),
                    ..LiveBody::default()
                });
            }
            self.load(request.db, request.scope, rows_changed).await?;
            let mut query = self.charges.list.to_params();
            query.extend(self.allocations.list.to_params());
            query.extend(self.history.list.to_params());
            Ok(LiveBody {
                html: self.render()?,
                query,
                ..LiveBody::default()
            })
        })
    }
}
