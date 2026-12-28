//! Purchase order detail (Bilimbi `Purchasing.Web.OrderLive`). Transitions
//! retain their action and reason on the server until the dialog answers.
use super::lists::{sort, TwoLineCell};
use super::order_panels::{resolve_panels, Grid, OrderPanel, HEADER_ACTION_SLOT};
use super::orders::{badge, label, supplier};
use super::{capabilities_in, render, text, Core, Flash};
use crate::{Order, OrderStatus, APPROVE_ORDERS, MANAGE_ORDERS};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision, Rendered};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BackLink, Button, EmptyState, FlashMap, FlexRow, Html, ListState, LivePanelAnchor,
    LivePanelStack, RowMode,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::SystemTime};

mod actions;
mod email;

#[derive(Template)]
#[template(path = "order_line_description.html")]
struct LineDescription {
    description: Html,
    dates: String,
}

const ORDERS_PATH: &str = "/supply-chain/purchase-orders";
#[derive(Clone, Copy)]
pub(super) enum Action {
    Submit { requires_approval: bool },
    Email,
    Send,
    Close,
    Cancel,
}
impl Action {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "submit" => Self::Submit {
                requires_approval: false,
            },
            "email" => Self::Email,
            "send" => Self::Send,
            "close" => Self::Close,
            "cancel" => Self::Cancel,
            _ => return None,
        })
    }
    fn key(self) -> &'static str {
        match self {
            Self::Submit { .. } => "submit",
            Self::Email => "email",
            Self::Send => "send",
            Self::Close => "close",
            Self::Cancel => "cancel",
        }
    }
}
struct Pending {
    action: Action,
    reason: String,
    /// The question and detail of the email that was previewed, never read
    /// again from the page's own copy of the order.
    email: Option<(String, String)>,
    revision: Option<String>,
    expected: Option<String>,
}
#[derive(Template)]
#[template(path = "order.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    order: Option<&'a Order>,
    back: Html,
    status_line: Html,
    facts: Html,
    lines: Html,
    actions: Html,
    history: Html,
    amendments: Html,
    dialog: Html,
    missing: Html,
    amendment_editor: Html,
    bottom_panels: Html,
}
#[derive(Template)]
#[template(path = "order_instant.html")]
struct Instant {
    id: String,
    value: Rendered,
}
#[derive(Template)]
#[template(path = "order_subtitle.html")]
struct Subtitle<'a> {
    badge: Html,
    opening: bool,
    supplier: &'a str,
    currency: &'a str,
}
#[derive(Template)]
#[template(path = "order_amendment_cell.html")]
struct AmendmentCell<'a> {
    reason: &'a str,
    added: usize,
    replaced: usize,
    compact: bool,
}

pub(super) struct OrderPage {
    core: Arc<Core>,
    id: i64,
    order: Option<Order>,
    can_cancel: bool,
    can_manage: bool,
    can_approve: bool,
    policy: Option<i64>,
    email: crate::order_email::Last,
    can_manage_suppliers: bool,
    pending: Option<Pending>,
    amendment: Option<super::order_amend::Editor>,
    flash: Flash,
    lines: Grid,
    history: Grid,
    amendments: Grid,
    display: DisplayContext,
    today: jiff::civil::Date,
    custom_line: String,
    panels: Vec<OrderPanel>,
    actors: HashMap<i64, String>,
}
impl OrderPage {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            order: None,
            can_cancel: false,
            can_manage: false,
            can_approve: false,
            policy: None,
            email: Default::default(),
            can_manage_suppliers: false,
            pending: None,
            amendment: None,
            flash: Flash::default(),
            lines: Grid::new(
                "order-lines-table",
                "lines_grid",
                "lines",
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("price", "Unit price"),
                    ("tax", "Tax %"),
                    ("total", "Line total"),
                    ("received", "Received"),
                    ("requested_on", "Requested"),
                    ("confirmed_on", "Confirmed"),
                ],
                &["quantity", "price", "tax", "total", "received"],
                query,
            )?,
            history: Grid::new(
                "order-events",
                "history_grid",
                "history",
                &[
                    ("at", "When"),
                    ("status", "Status"),
                    ("from", "From"),
                    ("actor", "By"),
                    ("reason", "Reason"),
                ],
                &[],
                query,
            )?,
            amendments: Grid::new(
                "order-amendment-list",
                "amendments_grid",
                "amendments",
                &[
                    ("number", "Amendment"),
                    ("actor", "By"),
                    ("at", "When"),
                    ("reason", "Reason"),
                ],
                &[],
                query,
            )?,
            display: DisplayContext::anonymous(),
            today: jiff::civil::Date::ZERO,
            custom_line: String::new(),
            panels: Vec::new(),
            actors: HashMap::new(),
        })
    }
    pub(super) fn title(&self) -> String {
        self.order.as_ref().map_or("Purchase order".into(), |o| {
            format!("Purchase order #{}", o.order_number)
        })
    }
    /// What the reader may do now in the company that owns the order.
    async fn grant(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let grants = match &self.order {
            Some(order) => capabilities_in(db, scope, order.company_id).await?,
            None => Default::default(),
        };
        self.can_manage_suppliers = grants.contains(crate::MANAGE_SUPPLIERS);
        self.can_manage = grants.contains(MANAGE_ORDERS);
        self.can_approve = grants.contains(APPROVE_ORDERS);
        self.can_cancel = grants.contains(crate::CANCEL_ORDERS)
            && self.order.as_ref().is_some_and(|o| {
                if crate::order_lifecycle::had_approver_decision(o) {
                    self.can_approve
                } else {
                    self.can_manage
                }
            });
        Ok(())
    }
    pub(super) fn submittable(o: &Order) -> bool {
        !o.opening
            && !o.lines.is_empty()
            && (o.status == OrderStatus::Draft
                || (o.status == OrderStatus::Submitted
                    && !o.approval_pending
                    && (o.approval_request_id.is_none() || o.amendment_count > 0)))
    }
    pub(super) async fn load(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        rows_changed: bool,
    ) -> Result<()> {
        self.display = self.core.display_context(db, scope).await?;
        if !rows_changed {
            return self.grant(db, scope).await;
        }
        self.policy = None;
        self.order = match self
            .core
            .purchasing
            .get_order_in_tenant(db, scope, self.id)
            .await
        {
            Ok(o) => o,
            Err(Error::NotFound | Error::Forbidden) => None,
            Err(e) => return Err(e),
        };
        self.grant(db, scope).await?;
        let company = self.order.as_ref().map(|order| order.company_id);
        self.today = super::today(db, scope.tenant(), company).await?;
        self.panels.clear();
        let fields = self.order.as_ref().map(|order| order.custom_fields.clone());
        let policy_company = self
            .order
            .as_ref()
            .filter(|o| self.can_manage && Self::submittable(o))
            .map(|o| o.company_id);
        if let Some(o) = &self.order {
            self.email = if o.status == OrderStatus::Approved {
                crate::order_email::last(&**db.get().await?, scope.tenant(), o).await?
            } else {
                Default::default()
            };
            self.panels = resolve_panels(db, scope, &self.core.panels, o).await?;
            let ids = o
                .events
                .iter()
                .flat_map(|e| {
                    [Some(e.actor_user_id), e.actor_impersonator_id]
                        .into_iter()
                        .flatten()
                })
                .chain(o.amendments.iter().flat_map(|a| {
                    [Some(a.amended_by_user_id), a.amended_by_impersonator_id]
                        .into_iter()
                        .flatten()
                }))
                .chain(
                    [
                        Some(o.created_by_user_id),
                        o.submitted_by_user_id,
                        o.approved_by_user_id,
                    ]
                    .into_iter()
                    .flatten(),
                );
            self.actors = self.core.resolve_users(db, scope, ids).await?;
            self.lines.columns.load(&o.lines, |l| l.id.to_string());
            self.history.columns.load(&o.events, |e| e.id.to_string());
            self.amendments
                .columns
                .load(&o.amendments, |a| a.id.to_string());
        } else {
            self.actors.clear();
            self.pending = None;
            self.amendment = None;
        }
        if let Some(company_id) = policy_company {
            let c = db.get_mut_to_read().await?;
            let tx = c.transaction().await?;
            match crate::order_approval::policy_on(&tx, scope, company_id).await {
                Ok(id) => self.policy = Some(id),
                Err(Error::Forbidden) => {}
                Err(_) => self
                    .flash
                    .error("Check this company’s purchase order approval rule before continuing."),
            }
            tx.commit().await?;
        }
        if let Some(fields) = &fields {
            self.custom_line =
                crate::custom::labelled(db, scope, crate::custom::ORDER, fields).await?;
        }
        Ok(())
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        match text(payload, "type") {
            "lines_grid" => self.lines.event(payload)?,
            "history_grid" => self.history.event(payload)?,
            "amendments_grid" => self.amendments.event(payload)?,
            "clear-flash" => {
                self.flash.clear(payload.get("key").and_then(Value::as_str));
                if let Some(editor) = &mut self.amendment {
                    editor.clear_flash(payload);
                }
            }
            "supplier_email" => {
                self.grant(db, scope).await?;
                self.save_email(db, scope, credential, text(payload, "email"))
                    .await?;
                return Ok(true);
            }
            "refresh_email" => {
                self.flash = Flash::default();
                return Ok(true);
            }
            "dismiss" => self.pending = None,
            "transition" | "confirm" => {
                self.grant(db, scope).await?;
                let action = if text(payload, "type") == "transition" {
                    Action::parse(text(payload, "action"))
                } else {
                    self.pending.as_ref().map(|p| p.action)
                };
                // An unknown action is not permitted, as Bilimbi's `permitted?/3`.
                let Some(action) = action else {
                    if text(payload, "type") == "transition" {
                        self.flash.forbidden("change purchase orders");
                    }
                    return Ok(true);
                };
                let permitted = match action {
                    Action::Cancel => self.can_cancel,
                    _ => self.can_manage,
                };
                if !permitted {
                    self.flash.forbidden("change purchase orders");
                } else if text(payload, "type") == "transition" {
                    let Some(order) = self.order.clone() else {
                        self.flash
                            .error("That purchase order is no longer available.");
                        return Ok(true);
                    };
                    if matches!(action, Action::Email) {
                        self.review_email(db, scope, credential, &order).await?;
                        return Ok(true);
                    }
                    let (action, revision, expected) = if matches!(action, Action::Submit { .. }) {
                        let c = db.get_mut_to_read().await?;
                        let tx = c.transaction().await?;
                        let review = crate::order_approval::review_submit(
                            &tx,
                            scope,
                            order.company_id,
                            &order,
                        )
                        .await;
                        tx.commit().await?;
                        match review {
                            Ok(quote) => (
                                Action::Submit {
                                    requires_approval: quote.requires_approval,
                                },
                                None,
                                Some(quote.expected),
                            ),
                            Err(_) => {
                                self.flash.error(
                                    "Check this company’s purchase order approval rule before continuing.",
                                );
                                return Ok(true);
                            }
                        }
                    } else {
                        (
                            action,
                            Some(crate::agent_operations::orders::revision(&order)),
                            None,
                        )
                    };
                    self.pending = Some(Pending {
                        action,
                        revision,
                        expected,
                        email: None,
                        reason: text(payload, "reason").chars().take(4096).collect(),
                    });
                } else if let Some(pending) = self.pending.take() {
                    self.run(db, scope, credential, pending).await?;
                }
                return Ok(true);
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }
    async fn run(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        pending: Pending,
    ) -> Result<()> {
        let company = self
            .order
            .as_ref()
            .map(|order| order.company_id)
            .filter(|id| *id > 0)
            .ok_or(Error::NotFound)?;
        let id = self.id;
        let (contract, reason, message) = match pending.action {
            Action::Submit { requires_approval } => (
                crate::agent_operations::orders::SUBMIT,
                None,
                if requires_approval {
                    "Order sent for approval."
                } else {
                    "Order confirmed."
                },
            ),
            Action::Email => (
                crate::agent_operations::email::KEY,
                None,
                "The order is being emailed.",
            ),
            Action::Send => (
                crate::agent_operations::orders::SEND,
                None,
                "Order marked as sent.",
            ),
            Action::Close => (
                crate::agent_operations::orders::CLOSE,
                Some(pending.reason.as_str()),
                "Order closed.",
            ),
            Action::Cancel => (
                crate::agent_operations::orders::CANCEL,
                Some(pending.reason.as_str()),
                "Order cancelled.",
            ),
        };
        let mut input = super::calls::action(company, "order_id", id, reason);
        if let Some(revision) = pending.revision {
            input["expected_revision"] = json!(revision);
        }
        if let Some(expected) = pending.expected {
            input["expected"] = json!(expected);
        }
        match super::calls::submit(
            db, &self.core, scope, credential, "confirm", contract, input,
        )
        .await?
        {
            Ok(_) => self.flash.success(message),
            Err(message) => self.flash.error(message),
        };
        Ok(())
    }
    fn instant(&self, id: String, at: SystemTime) -> Result<Html> {
        render(&Instant {
            id,
            value: self.display.render(
                jiff::Timestamp::try_from(at).map_err(|_| Error::Internal)?,
                Format::DateTime,
                Precision::Second,
            ),
        })
    }
    pub(super) fn render(&self) -> Result<String> {
        let mut back = Html::EMPTY;
        back.push(&self.email_button()?);
        if let Some(approval_id) = self.order.as_ref().and_then(|o| o.approval_request_id) {
            back.push(&render(&Button {
                id: "order-open-approval",
                href: &format!("/workflow/approvals/{approval_id}"),
                body: Html::text("Open approval"),
                ..Button::default()
            })?);
        }
        back.push(&render(&BackLink {
            href: ORDERS_PATH,
            title: "Back to purchase orders",
            ..BackLink::default()
        })?);
        for panel in &self.panels {
            if panel.slot == HEADER_ACTION_SLOT {
                back.push(&render(&LivePanelAnchor { id: &panel.spec.id })?);
            }
        }
        let bottom_ids: Vec<&str> = self
            .panels
            .iter()
            .filter(|panel| panel.slot != HEADER_ACTION_SLOT)
            .map(|panel| panel.spec.id.as_str())
            .collect();
        let bottom_panels = if bottom_ids.is_empty() {
            Html::EMPTY
        } else {
            render(&LivePanelStack {
                parts: &[],
                panel_ids: &bottom_ids,
            })?
        };
        let mut view = View {
            flash: self.flash.map(),
            order: self.order.as_ref(),
            back,
            status_line: Html::EMPTY,
            facts: Html::EMPTY,
            lines: Html::EMPTY,
            actions: Html::EMPTY,
            history: Html::EMPTY,
            amendments: Html::EMPTY,
            dialog: Html::EMPTY,
            bottom_panels,
            amendment_editor: match &self.amendment {
                Some(editor) => editor.render(&self.display)?,
                None => Html::EMPTY,
            },
            missing: render(
                &EmptyState::missing(
                    "This purchase order is not available.",
                    "It may belong to another company, or the link is out of date.",
                )
                .id("order-missing")
                .action(render(&Button {
                    href: ORDERS_PATH,
                    body: Html::text("Back to purchase orders"),
                    ..Button::default()
                })?),
            )?,
        };
        if let Some(o) = &self.order {
            view.status_line = render(&Subtitle {
                badge: badge(o.status)?,
                opening: o.opening,
                supplier: supplier(o),
                currency: &o.currency_code,
            })?;
            view.facts = self.facts(o)?;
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
                                            super::format_date(&self.display, iso)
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
                                    super::format_qty(l.already_billed_quantity)
                                )
                            });
                            render(&TwoLineCell {
                                first: &format!("{} {}", super::format_qty(l.quantity), l.unit),
                                second: billed.as_deref().filter(|_| !compact),
                            })?
                        })
                        .cell(
                            "requested_on",
                            super::date_cell(&self.display, l.requested_on.as_deref()),
                        )
                        .cell(
                            "confirmed_on",
                            super::date_cell(&self.display, l.confirmed_on.as_deref()),
                        )
                        .slot("price", Html::text(&super::format_price(l.unit_price)))
                        .slot(
                            "tax",
                            Html::text(&l.tax_rate.map_or("—".into(), super::format_qty)),
                        )
                        .slot(
                            "total",
                            Html::text(&bilibi_locale::money(l.line_total, o.minor_units)),
                        )
                        .slot(
                            "received",
                            Html::text(&super::format_qty(l.received_quantity)),
                        ))
                })
                .collect::<Result<Vec<_>>>()?;
            view.lines = self.lines.table(
                "Order lines",
                rows,
                EmptyState::missing(
                    "No lines",
                    "A draft needs at least one line before it is submitted.",
                ),
            )?;
            view.actions = self.actions(o)?;
            let actor = |u, imp| super::actor_label(&self.actors, u, imp);
            let mut events: Vec<_> = o.events.iter().collect();
            sort(&mut events, &self.history.list, |a, b, c| match c {
                "status" => a.to_status.as_str().cmp(b.to_status.as_str()),
                "from" => a
                    .from_status
                    .map(OrderStatus::as_str)
                    .cmp(&b.from_status.map(OrderStatus::as_str)),
                "actor" => actor(a.actor_user_id, a.actor_impersonator_id)
                    .cmp(&actor(b.actor_user_id, b.actor_impersonator_id)),
                "reason" => a.reason.cmp(&b.reason),
                _ => a.occurred_at.cmp(&b.occurred_at),
            });
            let rows = events
                .into_iter()
                .map(|e| {
                    Ok(FlexRow::new(format!("order-event-{}", e.id))
                        .slot(
                            "at",
                            self.instant(format!("order-event-at-{}", e.id), e.occurred_at)?,
                        )
                        .slot("status", badge(e.to_status)?)
                        .slot(
                            "from",
                            Html::text(&e.from_status.map_or("—".into(), |s| label(s.as_str()))),
                        )
                        .slot(
                            "actor",
                            Html::text(&actor(e.actor_user_id, e.actor_impersonator_id)),
                        )
                        .slot("reason", Html::text(e.reason.as_deref().unwrap_or("—"))))
                })
                .collect::<Result<Vec<_>>>()?;
            view.history = self.history.table(
                "History",
                rows,
                EmptyState::missing("No history", "Status changes appear here."),
            )?;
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
            if !o.amendments.is_empty() {
                view.amendments = self.amendments.table(
                    "Amendments",
                    rows,
                    EmptyState::missing("No amendments", "Recorded amendments appear here."),
                )?;
            }
            view.dialog = match self.pending.as_ref() {
                Some(Pending {
                    email: Some((question, detail)),
                    ..
                }) => super::order_confirm::email(question, detail)?,
                Some(pending) => super::order_confirm::dialog(o, pending.action)?,
                None => Html::EMPTY,
            };
        }
        view.render().map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for OrderPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let changed = match request.input {
                LiveInput::Refresh => true,
                LiveInput::Params(q) => {
                    for grid in [&mut self.lines, &mut self.history, &mut self.amendments] {
                        grid.list = ListState::parse(q, Arc::new(grid.list.spec().clone()))
                            .map_err(|_| Error::Internal)?;
                    }
                    self.pending = None;
                    self.amendment = None;
                    true
                }
                LiveInput::Event(p) if text(p, "type").starts_with("amend_") => {
                    self.grant(request.db, request.scope).await?;
                    if !self.can_manage {
                        self.amendment = None;
                        self.flash.forbidden("change purchase orders");
                    } else if text(p, "type") == "amend_cancel" {
                        self.amendment = None;
                    } else if text(p, "type") == "amend_open" {
                        self.pending = None;
                        if let Some(o) = &self.order {
                            let company = o.company_id;
                            let taxes = self
                                .core
                                .purchasing
                                .list_tax_codes(request.db, request.scope, company, false)
                                .await?;
                            self.amendment =
                                Some(super::order_amend::Editor::new(company, o, taxes));
                        }
                    } else if let Some(editor) = &mut self.amendment {
                        if editor
                            .event(request.db, &self.core, request.scope, request.credential, p)
                            .await?
                        {
                            self.amendment = None;
                            self.flash.success("Order amended.");
                        }
                    }
                    true
                }
                LiveInput::Event(p) => {
                    self.event(request.db, request.scope, request.credential, p)
                        .await?
                }
            };
            self.load(request.db, request.scope, changed).await?;
            let mut query = self.lines.list.to_params();
            query.extend(self.history.list.to_params());
            query.extend(self.amendments.list.to_params());
            Ok(LiveBody {
                html: self.render()?,
                query,
                ..LiveBody::default()
            })
        })
    }

    fn panels(&self) -> Vec<PanelSpec> {
        if self.order.is_none() {
            return Vec::new();
        }
        self.panels.iter().map(|panel| panel.spec.clone()).collect()
    }
}
