//! One goods receipt with draft edits, post, cancel and reverse (Bilimbi
//! `Receiving.Web.ReceiptLive`). For transitions the
//! page keeps the action and its reason on the server until the dialog
//! answers, and checks the action's capability again on both events.
use super::attachments::{self, uploads};
use super::lists::{sort, Grid, TwoLineCell};
use super::receipt_panels::{
    accepts_quantity, action_allowed, confirm_dialog, render_actions, resolve_panels, Action,
    ReceiptPanel, HEADER_ACTION_SLOT, NEED_RECEIVE, NEED_RECEIVE_REVERSE,
};
use super::{address, badge, capabilities, label, render, text, Core, Flash};
use crate::contributions::{LANDED_COSTS_PATH, RECEIPTS_PATH};
use crate::files::{self, FileReadState};
use crate::{
    Receipt, ReceiptKind, ReceiptLineLandedSummary, ReceiptStatus, MANAGE_RECEIPTS, POST_RECEIPTS,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision, Rendered};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BackLink, Button, EmptyState, Fact, Facts, FlashMap, FlexRow, Html, LivePanelAnchor,
    LivePanelStack, StatusKind, Uploads,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::SystemTime};

#[derive(Clone)]
struct Pending {
    action: Action,
    reason: String,
    revision: Option<String>,
}

#[derive(Template)]
#[template(path = "receipt.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    receipt: Option<&'a Receipt>,
    back: Html,
    status_line: Html,
    facts: Html,
    lines: Html,
    attachments: Html,
    actions: Html,
    history: Html,
    dialog: Html,
    missing: Html,
    bottom_panels: Html,
}
#[derive(Template)]
#[template(path = "instant.html")]
struct Instant {
    id: String,
    value: Rendered,
}
#[derive(Template)]
#[template(path = "receipt_subtitle.html")]
struct Subtitle {
    badge: Html,
    kind: &'static str,
    order_number: i64,
}
#[derive(Template)]
#[template(path = "receipt_link.html")]
struct Link<'a> {
    id: &'a str,
    href: &'a str,
    body: String,
    after: Html,
}

pub(super) struct ReceiptPage {
    core: Arc<Core>,
    id: i64,
    receipt: Option<Receipt>,
    landed_summaries: Vec<ReceiptLineLandedSummary>,
    can_allocate: bool,
    can_manage: bool,
    can_post: bool,
    can_receive: bool,
    pending: Option<Pending>,
    editing: Option<super::receipt_draft::Editing>,
    can_edit: bool,
    cancel_reason: String,
    reverse_reason: String,
    flash: Flash,
    redirect: Option<(String, String)>,
    lines: Grid,
    history: Grid,
    display: DisplayContext,
    panels: Vec<ReceiptPanel>,
    actors: HashMap<i64, String>,
    file_states: HashMap<String, FileReadState>,
    uploads: Uploads,
}
impl ReceiptPage {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            receipt: None,
            landed_summaries: Vec::new(),
            can_allocate: false,
            can_manage: false,
            can_post: false,
            can_receive: false,
            pending: None,
            editing: None,
            can_edit: false,
            cancel_reason: String::new(),
            reverse_reason: String::new(),
            flash: Flash::default(),
            redirect: None,
            lines: Grid::new(
                "receipt-lines-table",
                "lines_grid",
                "lines",
                &[
                    ("number", "#"),
                    ("order_line", "Order line"),
                    ("description", "Description"),
                    ("ordered", "Ordered"),
                    ("accepted", "Accepted"),
                    ("rejected", "Rejected"),
                    ("reason", "Rejection reason"),
                ],
                &["ordered", "accepted", "rejected"],
                query,
            )?,
            history: Grid::new(
                "receipt-events",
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
            display: DisplayContext::anonymous(),
            panels: Vec::new(),
            actors: HashMap::new(),
            file_states: HashMap::new(),
            uploads: uploads(),
        })
    }
    pub(super) fn title(&self) -> String {
        self.receipt.as_ref().map_or("Goods receipt".into(), |r| {
            format!("Goods receipt #{}", r.receipt_number)
        })
    }
    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let grants = capabilities(db, scope).await?;
        self.can_manage = grants.contains(MANAGE_RECEIPTS);
        self.can_allocate =
            grants.contains(crate::MANAGE_COSTS) && grants.contains(crate::VIEW_COSTS);
        self.can_post = grants.contains(POST_RECEIPTS);
        self.can_receive = grants.contains(bilibi_supply_chain_purchasing::RECEIVE_ORDERS);
        Ok(())
    }
    pub(super) async fn load(&mut self, db: &Db, scope: &Scope, rows_changed: bool) -> Result<()> {
        self.grants(db, scope).await?;
        self.display = self.core.display_context(db, scope).await?;
        if !rows_changed {
            return Ok(());
        }
        self.receipt = match self
            .core
            .receiving
            .get_receipt_in_tenant(db, scope, self.id)
            .await
        {
            Ok(r) => r,
            Err(Error::NotFound | Error::Forbidden) => None,
            Err(e) => return Err(e),
        };
        self.can_edit = match &self.receipt {
            Some(r)
                if r.status == ReceiptStatus::Draft
                    && !r.opening
                    && r.kind == ReceiptKind::Receipt =>
            {
                Self::may_edit(db, scope, r.company_id).await?
            }
            _ => false,
        };
        if !self.can_edit {
            self.editing = None;
        }
        self.panels.clear();
        if let Some(r) = &self.receipt {
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| !action_allowed(r, pending.action))
            {
                self.pending = None;
            }
            self.panels = resolve_panels(db, scope, &self.core.panels, r).await?;
            let ids = [
                Some(r.created_by_user_id),
                r.created_by_impersonator_id,
                r.posted_by_user_id,
                r.posted_by_impersonator_id,
            ]
            .into_iter()
            .flatten()
            .chain(r.events.iter().flat_map(|e| {
                [Some(e.actor_user_id), e.actor_impersonator_id]
                    .into_iter()
                    .flatten()
            }));
            self.actors = self.core.resolve_users(db, scope, ids).await?;
            self.landed_summaries = self
                .core
                .receiving
                .receipt_landed_summaries(db, scope, r.company_id, r.id)
                .await
                .unwrap_or_default();
            self.lines.columns.load(&r.lines, |l| l.id.to_string());
            self.history.columns.load(&r.events, |e| e.id.to_string());
            self.file_states =
                files::read_states(&self.core.receiving.media, db, scope, &r.files).await?;
        } else {
            self.actors.clear();
            self.landed_summaries.clear();
            self.file_states.clear();
            self.pending = None;
        }
        Ok(())
    }
    async fn may_edit(db: &Db, scope: &Scope, company: i64) -> Result<bool> {
        let grants =
            bilibi_authz::effective_grants_in_company(&**db.get().await?, scope, Some(company))
                .await?
                .allowed;
        Ok(grants.contains(MANAGE_RECEIPTS)
            && (grants.contains(bilibi_supply_chain_purchasing::VIEW)
                || grants.contains(bilibi_supply_chain_purchasing::RECEIVE_ORDERS)))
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
            "clear-flash" => self.flash.clear(payload.get("key").and_then(Value::as_str)),
            "dismiss" => self.pending = None,
            "close_receipt" => self.editing = None,
            kind @ ("edit_receipt" | "receipt_form" | "update_receipt") => {
                let Some(receipt) = &self.receipt else {
                    return Err(Error::NotFound);
                };
                if !self.can_edit || !Self::may_edit(db, scope, receipt.company_id).await? {
                    self.editing = None;
                    self.flash.forbidden("change goods receipts");
                    return Ok(true);
                }
                if kind == "edit_receipt" {
                    self.pending = None;
                    match self
                        .core
                        .purchasing
                        .receipt_source(db, scope, receipt.order_id)
                        .await
                    {
                        Ok(Some(order)) if order.company_id == receipt.company_id => {
                            if receipt.lines.iter().any(|saved| {
                                !order.lines.iter().any(|l| l.id == saved.order_line_id)
                            }) {
                                self.flash
                                    .error("Check the amended order lines before saving.");
                            }
                            self.editing = Some(super::receipt_draft::Editing::new(receipt, order));
                        }
                        Ok(_) | Err(Error::NotFound) => {
                            self.flash.error(crate::Refusal::OrderNotFound.text())
                        }
                        Err(Error::Forbidden) => self.flash.forbidden("change goods receipts"),
                        Err(error) => return Err(error),
                    }
                    return Ok(false);
                }
                let Some(edit) = &mut self.editing else {
                    return Ok(false);
                };
                edit.draft.read_form(payload);
                if kind == "update_receipt" {
                    let mut input = super::calls::receipt(
                        receipt.company_id,
                        &edit.draft.input(receipt.order_id),
                    );
                    input
                        .as_object_mut()
                        .ok_or(Error::Internal)?
                        .remove("order_id");
                    input["receipt_id"] = json!(receipt.id);
                    input["expected_revision"] = json!(edit.revision);
                    match super::calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "update_receipt",
                        crate::agent::UPDATE,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => {
                            self.editing = None;
                            self.flash.success("Draft goods receipt saved.");
                            return Ok(true);
                        }
                        Err(message) => self.flash.error(message),
                    }
                }
            }
            "attach_files" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("change goods receipts");
                    return Ok(true);
                }
                let Some(receipt) = &self.receipt else {
                    return Err(Error::NotFound);
                };
                return attachments::attach(
                    db,
                    &self.core,
                    scope,
                    credential,
                    receipt.company_id,
                    receipt.id,
                    &mut self.uploads,
                    &mut self.flash,
                )
                .await;
            }
            kind @ ("transition" | "confirm") => {
                self.grants(db, scope).await?;
                let action = if kind == "transition" {
                    Action::parse(text(payload, "action"))
                } else {
                    self.pending.as_ref().map(|p| p.action)
                };
                // A confirm with nothing pending does nothing; an unknown
                // action is refused like one the scope may not take. A
                // refusal keeps the held action, so the dialog stays open
                // beside the flash, as Bilimbi's.
                let permitted = action.is_some_and(|a| a.permitted(self.can_manage, self.can_post));
                if !permitted && (kind == "transition" || action.is_some()) {
                    self.flash.forbidden("change goods receipts");
                    return Ok(true);
                }
                if let Some(action) = action {
                    if kind == "transition" {
                        let revision = if matches!(action, Action::Post) {
                            let Some(receipt) = &self.receipt else {
                                self.flash
                                    .error("That goods receipt is no longer available.");
                                return Ok(true);
                            };
                            let order = match self
                                .core
                                .purchasing
                                .receipt_source(db, scope, receipt.order_id)
                                .await
                            {
                                Ok(Some(order)) => order,
                                Ok(None) | Err(Error::NotFound) => {
                                    self.flash.error(crate::Refusal::OrderNotFound.text());
                                    return Ok(true);
                                }
                                Err(Error::Forbidden) => {
                                    self.flash.forbidden("change goods receipts");
                                    return Ok(true);
                                }
                                Err(error) => return Err(error),
                            };
                            Some(
                                crate::agent::post_revision(
                                    &**db.get().await?,
                                    scope.tenant(),
                                    receipt.company_id,
                                    receipt,
                                    &order,
                                )
                                .await?,
                            )
                        } else {
                            None
                        };
                        let reason: String = text(payload, "reason").chars().take(4096).collect();
                        match action {
                            Action::Cancel => self.cancel_reason = reason.clone(),
                            Action::Reverse => self.reverse_reason = reason.clone(),
                            Action::Post => {}
                        }
                        self.pending = Some(Pending {
                            action,
                            revision,
                            reason,
                        });
                    } else if let Some(pending) = self.pending.take() {
                        // A transport error puts the held action back. A
                        // refusal does the same inside `run`, so the dialog
                        // and the typed reason stay.
                        if let Err(error) = self.run(db, scope, credential, pending.clone()).await {
                            self.pending = Some(pending);
                            return Err(error);
                        }
                    }
                }
                return Ok(true);
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }
    /// The operation authorizes each action for the scope's actor when it runs
    /// and records who performed it; the page passes no actor.
    async fn run(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        pending: Pending,
    ) -> Result<()> {
        let company = self
            .receipt
            .as_ref()
            .map(|receipt| receipt.company_id)
            .filter(|id| *id > 0)
            .ok_or(Error::NotFound)?;
        let id = self.id;
        let (contract, mut input) = match pending.action {
            Action::Post => (crate::agent::POST, super::calls::action(company, id, None)),
            Action::Cancel => (
                crate::agent::CANCEL,
                super::calls::action(company, id, Some(pending.reason.as_str())),
            ),
            Action::Reverse => (
                crate::agent::REVERSE,
                super::calls::action(company, id, Some(pending.reason.as_str())),
            ),
        };
        if let Some(revision) = pending.revision.as_deref() {
            input["expected_revision"] = json!(revision);
        }
        match super::calls::submit(
            db, &self.core, scope, credential, "confirm", contract, input,
        )
        .await
        {
            Ok(Ok(saved)) => {
                self.cancel_reason.clear();
                self.reverse_reason.clear();
                match pending.action {
                    Action::Post => self.flash.success(
                        "Receipt posted, and received quantities on the order are updated.",
                    ),
                    Action::Cancel => self.flash.success("Draft receipt cancelled."),
                    Action::Reverse => {
                        self.redirect = Some((
                            address(saved.number("id")?),
                            format!(
                                "Receipt reversed by goods receipt {}.",
                                saved.number("receipt_number")?
                            ),
                        ))
                    }
                }
            }
            Ok(Err(message)) => {
                let needs_receive = message == super::calls::permission()
                    && !self.can_receive
                    && self.receipt.as_ref().is_some_and(accepts_quantity);
                self.flash.error(match (needs_receive, pending.action) {
                    (true, Action::Post) => NEED_RECEIVE.to_owned(),
                    (true, Action::Reverse) => NEED_RECEIVE_REVERSE.to_owned(),
                    _ => message,
                });
                self.pending = Some(pending);
            }
            Err(error) => {
                self.pending = Some(pending);
                return Err(error);
            }
        }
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
    fn facts(&self, r: &Receipt) -> Result<Html> {
        let actor = |user: Option<i64>, impersonator: Option<i64>| {
            user.map_or_else(
                || "—".into(),
                |u| super::actor_label(&self.actors, u, impersonator),
            )
        };
        let link = |id: &str, href: &str, body: String, after: Html| {
            render(&Link {
                id,
                href,
                body,
                after,
            })
        };
        let mut items = vec![
            Fact {
                title: "Purchase order",
                value: link(
                    "receipt-order-link",
                    &format!("/supply-chain/purchase-orders/{}", r.order_id),
                    format!("PO #{}", r.order_number),
                    Html::EMPTY,
                )?,
                ..Fact::default()
            },
            Fact {
                title: "Received on",
                value: Html::text(&super::format_date(&self.display, &r.received_on)),
                ..Fact::default()
            },
            Fact {
                title: "Delivery note",
                value: Html::text(r.supplier_reference.as_deref().unwrap_or("—")),
                ..Fact::default()
            },
            Fact {
                title: "Recorded by",
                value: Html::text(&actor(
                    Some(r.created_by_user_id),
                    r.created_by_impersonator_id,
                )),
                ..Fact::default()
            },
        ];
        if let Some(at) = r.posted_at {
            let mut value = Html::text(&format!(
                "by {} ",
                actor(r.posted_by_user_id, r.posted_by_impersonator_id)
            ));
            value.push(&self.instant("receipt-posted-at".into(), at)?);
            items.push(Fact {
                title: "Posted",
                value,
                ..Fact::default()
            });
        }
        if let Some(reference) = &r.opening_reference {
            items.push(Fact {
                title: "Opening reference",
                value: Html::text(reference),
                ..Fact::default()
            });
        }
        if r.opening {
            items.push(Fact {
                title: "Stock",
                value: Html::text(if r.kind == ReceiptKind::Receipt {
                    "Counted in the opening balance"
                } else {
                    "No change"
                }),
                ..Fact::default()
            });
        }
        if !self.landed_summaries.is_empty() {
            let mut by_curr: std::collections::BTreeMap<(&str, u32), rust_decimal::Decimal> =
                std::collections::BTreeMap::new();
            for s in &self.landed_summaries {
                let entry = by_curr
                    .entry((s.currency_code.as_str(), s.minor_units))
                    .or_default();
                *entry = entry.saturating_add(s.allocated_amount);
            }
            let text_val = by_curr
                .into_iter()
                .map(|((c, units), a)| format!("{c} {}", bilibi_locale::money(a, units)))
                .collect::<Vec<_>>()
                .join(", ");
            items.push(Fact {
                title: "Allocated landed cost",
                value: Html::text(&text_val),
                ..Fact::default()
            });
        }
        if let Some((notice, number)) = r.delivery_notice_id.zip(r.delivery_notice_number) {
            let href = bilibi_supply_chain_purchasing::delivery_notice_path(notice);
            let body = format!("Notice #{number}");
            items.push(Fact {
                title: "Delivery notice",
                value: link("receipt-notice-link", &href, body, Html::EMPTY)?,
                ..Fact::default()
            });
        }
        if let Some(original) = r.reverses_receipt_id {
            items.push(Fact {
                title: "Reverses",
                value: link(
                    "receipt-reverses-link",
                    &address(original),
                    format!("GR #{}", r.reverses_receipt_number.unwrap_or_default()),
                    Html::text(r.reason.as_deref().unwrap_or_default()),
                )?,
                ..Fact::default()
            });
        }
        if let Some(reversal) = r.reversed_by_receipt_id {
            items.push(Fact {
                title: "Reversed by",
                value: link(
                    "receipt-reversed-by-link",
                    &address(reversal),
                    format!("GR #{}", r.reversed_by_receipt_number.unwrap_or_default()),
                    Html::EMPTY,
                )?,
                ..Fact::default()
            });
        }
        items.push(Fact {
            title: "Notes",
            value: Html::text(r.notes.as_deref().unwrap_or("—")),
            ..Fact::default()
        });
        render(&Facts {
            id: "receipt-facts",
            items,
        })
    }
    fn actions(&self, r: &Receipt) -> Result<Html> {
        render_actions(
            r,
            self.can_manage,
            self.can_post,
            self.can_receive,
            &self.cancel_reason,
            &self.reverse_reason,
        )
    }
    fn dialog(&self, r: &Receipt) -> Result<Html> {
        if let Some(edit) = &self.editing {
            return edit.render(r, &self.flash);
        }
        match &self.pending {
            Some(pending) => confirm_dialog(r, pending.action),
            None => Ok(Html::EMPTY),
        }
    }
    pub(super) fn render(&self) -> Result<String> {
        let mut back = Html::EMPTY;
        if self.can_edit {
            back.push(&render(&Button {
                id: "edit-receipt",
                button_type: "button",
                event: "edit_receipt",
                body: Html::text("Edit"),
                ..Button::default()
            })?);
        }
        if let Some(r) = &self.receipt {
            if self.can_allocate
                && r.status == ReceiptStatus::Posted
                && r.kind == ReceiptKind::Receipt
                && !r.opening
                && r.reversed_by_receipt_id.is_none()
            {
                let href = format!("{LANDED_COSTS_PATH}?receipt={}", r.id);
                let btn = render(&Button {
                    id: "receipt-add-landed-cost",
                    href: &href,
                    body: Html::text("Add landed cost"),
                    ..Button::default()
                })?;
                back.push(&btn);
            }
        }
        back.push(&render(&BackLink {
            href: RECEIPTS_PATH,
            title: "Back to goods receipts",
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
            receipt: self.receipt.as_ref(),
            back,
            status_line: Html::EMPTY,
            facts: Html::EMPTY,
            lines: Html::EMPTY,
            attachments: Html::EMPTY,
            actions: Html::EMPTY,
            history: Html::EMPTY,
            dialog: Html::EMPTY,
            bottom_panels,
            missing: render(
                &EmptyState::missing(
                    "This goods receipt is not available.",
                    "It may belong to another company, or the link is out of date.",
                )
                .id("receipt-missing")
                .action(render(&Button {
                    href: RECEIPTS_PATH,
                    body: Html::text("Back to goods receipts"),
                    ..Button::default()
                })?),
            )?,
        };
        let Some(r) = &self.receipt else {
            return view.render().map_err(|_| Error::Internal);
        };
        view.status_line = render(&Subtitle {
            badge: badge(r.status)?,
            kind: r.kind_text(),
            order_number: r.order_number,
        })?;
        view.facts = self.facts(r)?;
        let mut lines: Vec<_> = r.lines.iter().collect();
        sort(&mut lines, &self.lines.list, |a, b, c| match c {
            "order_line" => a.order_line_number.cmp(&b.order_line_number),
            "description" => a.description.cmp(&b.description),
            "ordered" => a.ordered_quantity.cmp(&b.ordered_quantity),
            "accepted" => a.received_quantity.cmp(&b.received_quantity),
            "rejected" => a.rejected_quantity.cmp(&b.rejected_quantity),
            "reason" => a.rejection_reason.cmp(&b.rejection_reason),
            _ => a.line_number.cmp(&b.line_number),
        });
        let rows = lines
            .into_iter()
            .map(|l| {
                FlexRow::new(l.id.to_string())
                    .slot("number", Html::text(&l.line_number.to_string()))
                    .slot("order_line", Html::text(&l.order_line_number.to_string()))
                    .slot("description", Html::text(&l.description))
                    .slot(
                        "ordered",
                        Html::text(&format!(
                            "{} {}",
                            bilibi_locale::quantity(l.ordered_quantity),
                            l.unit
                        )),
                    )
                    .slot(
                        "accepted",
                        Html::text(&bilibi_locale::quantity(l.received_quantity)),
                    )
                    .slot(
                        "rejected",
                        Html::text(&bilibi_locale::quantity(l.rejected_quantity)),
                    )
                    .slot(
                        "reason",
                        Html::text(l.rejection_reason.as_deref().unwrap_or("—")),
                    )
            })
            .collect();
        view.lines = self.lines.table(
            "Receipt lines",
            rows,
            EmptyState::missing("No lines", "A receipt records at least one line."),
        )?;
        let editable = r.status == ReceiptStatus::Draft && self.can_manage;
        view.attachments = attachments::card(
            "receipt",
            &r.files,
            &self.file_states,
            &self.uploads,
            editable,
        )?;
        view.actions = self.actions(r)?;
        let actor = |u, imp| super::actor_label(&self.actors, u, imp);
        let mut events: Vec<_> = r.events.iter().collect();
        sort(&mut events, &self.history.list, |a, b, c| match c {
            "status" => a.to_status.as_str().cmp(b.to_status.as_str()),
            "from" => a
                .from_status
                .map(ReceiptStatus::as_str)
                .cmp(&b.from_status.map(ReceiptStatus::as_str)),
            "actor" => actor(a.actor_user_id, a.actor_impersonator_id)
                .cmp(&actor(b.actor_user_id, b.actor_impersonator_id)),
            "reason" => a.reason.cmp(&b.reason),
            _ => a.occurred_at.cmp(&b.occurred_at),
        });
        let rows = events
            .into_iter()
            .map(|e| {
                Ok(FlexRow::new(format!("receipt-event-{}", e.id))
                    .slot(
                        "at",
                        self.instant(format!("receipt-event-at-{}", e.id), e.occurred_at)?,
                    )
                    .slot(
                        "status",
                        render(&TwoLineCell {
                            first: badge(e.to_status)?,
                            second: r.opening.then_some(r.kind_text()),
                        })?,
                    )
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
            "Status history",
            rows,
            EmptyState::missing("No status changes", "Status changes appear here."),
        )?;
        view.dialog = self.dialog(r)?;
        view.render().map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for ReceiptPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let changed = match request.input {
                LiveInput::Refresh => true,
                LiveInput::Params(q) => {
                    self.lines.params(q)?;
                    self.history.params(q)?;
                    self.pending = None;
                    self.cancel_reason.clear();
                    self.reverse_reason.clear();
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
            let (redirect, flash) = self
                .redirect
                .take()
                .map_or((None, None), |(path, message)| {
                    (Some(path), Some((StatusKind::Success, message)))
                });
            Ok(LiveBody {
                html: self.render()?,
                query,
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }

    fn panels(&self) -> Vec<PanelSpec> {
        if self.receipt.is_none() {
            return Vec::new();
        }
        self.panels.iter().map(|panel| panel.spec.clone()).collect()
    }

    fn uploads(&mut self) -> Option<&mut Uploads> {
        Some(&mut self.uploads)
    }
}
