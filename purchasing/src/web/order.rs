//! Purchase order detail (Bilimbi `Purchasing.Web.OrderLive`). Transitions
//! retain their action and reason on the server until the dialog answers.
use super::order_panels::{resolve_panels, Grid, HostedPanel, HEADER_ACTION_SLOT};
use super::orders::{badge, supplier};
use super::{capabilities_in, render, text, Core, Flash};
use crate::order_approval::Submission;
use crate::{Order, OrderStatus, APPROVE_ORDERS, MANAGE_ORDERS};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision, Rendered};
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BackLink, Button, EmptyState, FlashMap, Html, ListState, LivePanelAnchor,
    LivePanelStack,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::SystemTime};

mod actions;
mod draft_edit;
mod email;

#[derive(Template)]
#[template(path = "order_line_description.html")]
pub(super) struct LineDescription {
    pub(super) description: Html,
    pub(super) dates: String,
}

const ORDERS_PATH: &str = "/supply-chain/purchase-orders";
const RECEIVING_VIEW: &str = "supply-chain.receiving.view";
const RECEIVING_MANAGE_RECEIPTS: &str = "supply-chain.receiving.receipts.manage";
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
#[derive(Template)]
#[template(path = "order_print.html")]
struct PrintOrder<'a> {
    buyer: &'a str,
    supplier: &'a str,
    status: String,
    details: String,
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
    draft_editor: Html,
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
pub(super) struct AmendmentCell<'a> {
    pub(super) reason: &'a str,
    pub(super) added: usize,
    pub(super) replaced: usize,
    pub(super) compact: bool,
}

pub(super) struct OrderPage {
    core: Arc<Core>,
    id: i64,
    order: Option<Order>,
    can_cancel: bool,
    can_manage: bool,
    can_approve: bool,
    can_receive: bool,
    policy: Option<Submission>,
    can_view_requests: bool,
    printing: bool,
    buyer: String,
    email: crate::order_email::Last,
    can_manage_suppliers: bool,
    pending: Option<Pending>,
    draft_edit: Option<draft_edit::DraftEditor>,
    amendment: Option<super::order_amend::Editor>,
    flash: Flash,
    lines: Grid,
    history: Grid,
    amendments: Grid,
    display: DisplayContext,
    today: jiff::civil::Date,
    custom_line: String,
    panels: Vec<HostedPanel>,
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
            can_receive: false,
            policy: None,
            can_view_requests: false,
            printing: false,
            buyer: String::new(),
            email: Default::default(),
            can_manage_suppliers: false,
            pending: None,
            draft_edit: None,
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
        self.can_view_requests = grants.contains(crate::VIEW_REQUESTS);
        self.can_manage_suppliers = grants.contains(crate::MANAGE_SUPPLIERS);
        self.can_manage = grants.contains(MANAGE_ORDERS);
        self.can_approve = grants.contains(APPROVE_ORDERS);
        self.can_receive =
            grants.contains(RECEIVING_VIEW) && grants.contains(RECEIVING_MANAGE_RECEIPTS);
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
        let company = self
            .order
            .as_ref()
            .and_then(|order| OrganisationId::new(order.company_id).ok());
        self.today = bilibi_datetime::company_today(&**db.get().await?, scope, company).await?;
        self.panels.clear();
        let fields = self.order.as_ref().map(|order| order.custom_fields.clone());
        let policy_order = self
            .order
            .as_ref()
            .filter(|o| self.can_manage && Self::submittable(o));
        if let Some(o) = &self.order {
            if self.printing {
                self.buyer = bilibi_company::identity(&**db.get().await?, scope, o.company_id)
                    .await?
                    .ok_or(Error::NotFound)?
                    .display_name;
            }
            self.email = if o.status == OrderStatus::Approved {
                crate::order_email::last(&**db.get().await?, scope.tenant(), o).await?
            } else {
                Default::default()
            };
            self.panels = resolve_panels(
                db,
                scope,
                &self.core.panels,
                super::ORDER_PANELS,
                o.id,
                o.company_id,
                o.status.as_str(),
            )
            .await?;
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
            if o.status != OrderStatus::Draft || o.opening {
                self.draft_edit = None;
            } else if let Some(editor) = &mut self.draft_edit {
                editor.refresh(db, &self.core, scope).await?;
            }
        } else {
            self.actors.clear();
            self.pending = None;
            self.draft_edit = None;
            self.amendment = None;
        }
        if let Some(order) = policy_order {
            let c = db.get_mut_to_read().await?;
            let tx = c.transaction().await?;
            match crate::order_approval::submission(&tx, scope, order).await {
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
            "print_order" | "close_print" => {
                self.printing = text(payload, "type") == "print_order";
                return Ok(true);
            }
            "lines_grid" => self.lines.event(payload)?,
            "history_grid" => self.history.event(payload)?,
            "amendments_grid" => self.amendments.event(payload)?,
            "clear-flash" => {
                self.flash.clear(payload.get("key").and_then(Value::as_str));
                if let Some(editor) = &mut self.amendment {
                    editor.clear_flash(payload);
                }
                if let Some(editor) = &mut self.draft_edit {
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
                            Ok(quote) if quote.ask => {
                                let mut input = super::calls::action(
                                    order.company_id,
                                    "order_id",
                                    order.id,
                                    None,
                                );
                                input["expected"] = json!(quote.expected);
                                match super::calls::submit(
                                    db,
                                    &self.core,
                                    scope,
                                    credential,
                                    "transition",
                                    crate::agent_operations::orders::SUBMIT,
                                    input,
                                )
                                .await?
                                {
                                    Ok(_) => self.flash.success("Order sent for approval."),
                                    Err(message) => self.flash.error(message),
                                }
                                return Ok(true);
                            }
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
        if let Some(order) = &self.order {
            if self.printing {
                if let Ok(details) = crate::order_email::details(order) {
                    return PrintOrder {
                        buyer: &self.buyer,
                        supplier: supplier(order),
                        status: super::orders::label(order.status.as_str()),
                        details,
                    }
                    .render()
                    .map_err(|_| Error::Internal);
                }
            }
            back.push(&self.submit_button(order)?);
            back.push(&self.email_button()?);
            if crate::order_email::figures_valid(order) {
                back.push(&render(&Button {
                    id: "order-print",
                    event: "print_order",
                    body: Html::text("Print"),
                    ..Button::default()
                })?);
            }
        }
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
            draft_editor: match &self.draft_edit {
                Some(editor) => editor.render(self.today)?,
                None => Html::EMPTY,
            },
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
            view.lines = self.lines_table(o)?;
            view.actions = self.actions(o)?;
            view.history = self.history_table(o)?;
            view.amendments = self.amendments_table(o)?;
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
                    self.draft_edit = None;
                    self.amendment = None;
                    true
                }
                LiveInput::Event(p) if text(p, "type").starts_with("edit_") => {
                    self.edit_event(request.db, request.scope, request.credential, p)
                        .await?
                }
                LiveInput::Event(p) if text(p, "type").starts_with("amend_") => {
                    self.amend_event(request.db, request.scope, request.credential, p)
                        .await?;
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
