//! One purchase request at `/supply-chain/purchase-requests/{id}`. The list
//! stays the only menu item; this page is where search, the list and a
//! notification open a request, so it offers the same
//! actions as the list's action modal (`request_actions.rs`). The page
//! contract is `README.md`.
use super::attachments::{self, uploads, UPLOAD_FILES};
use super::lists::{columns, table};
use super::request_actions::RequestActions;
use super::request_draft::RequestDraft;
use super::{render, Core, Flash};
use crate::request_files::{self, FileReadState};
use crate::{Request, RequestLine, RequestStatus, Supplier, MANAGE_ORDERS, MANAGE_REQUESTS};
use askama::Template;
use bilibi_agent_api::ContractFileRef;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, EmptyState, Fact, Facts, FlashMap, FlexRow, Html, ListColumns,
    ListSpec, ListState, RecordLink, Uploads,
};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};

const REQUESTS_PATH: &str = "/supply-chain/purchase-requests";

#[derive(Template)]
#[template(path = "request.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    request: Option<&'a Request>,
    back: Html,
    facts: Html,
    lines: Html,
    attachments: Html,
    actions: Html,
    dialog: Html,
    missing: Html,
}

pub(super) struct RequestPage {
    core: Arc<Core>,
    id: i64,
    request: Option<Request>,
    actions: RequestActions,
    suppliers: Vec<Supplier>,
    people: HashMap<i64, String>,
    custom_line: String,
    can_manage: bool,
    editing: Option<RequestDraft>,
    file_states: HashMap<String, FileReadState>,
    uploads: Uploads,
    display: bilibi_datetime::DisplayContext,
    flash: Flash,
}

impl RequestPage {
    pub(super) fn new(core: Arc<Core>, path: &HashMap<String, String>) -> Self {
        Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            request: None,
            actions: RequestActions::default(),
            suppliers: Vec::new(),
            people: HashMap::new(),
            custom_line: String::new(),
            can_manage: false,
            editing: None,
            file_states: HashMap::new(),
            uploads: uploads(),
            display: bilibi_datetime::DisplayContext::anonymous(),
            flash: Flash::default(),
        }
    }

    pub(super) async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.display = self.core.display_context(db, scope).await?;
        self.request = match self
            .core
            .purchasing
            .get_request_in_tenant(db, scope, self.id)
            .await
        {
            Ok(request) => request,
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        self.suppliers.clear();
        self.can_manage = false;
        self.file_states.clear();
        if let Some(request) = &self.request {
            let company = request.company_id;
            let created_by = request.created_by_user_id;
            let created_imp = request.created_by_impersonator_id;
            let shown = decision(request);
            let dec_actor = shown.as_ref().map(|shown| shown.user_id);
            let dec_imp = shown.as_ref().and_then(|shown| shown.impersonator_id);
            let is_approved = request.status == RequestStatus::Approved;
            self.actions
                .grant(db, scope, std::slice::from_ref(request), &mut self.flash)
                .await?;
            self.can_manage = self.actions.holds(company, MANAGE_REQUESTS);
            self.file_states =
                request_files::read_states(&self.core.purchasing.media, db, scope, &request.files)
                    .await?;
            if self.actions.holds(company, MANAGE_ORDERS) && is_approved {
                let purchasing = &self.core.purchasing;
                self.suppliers =
                    super::or_empty(purchasing.list_suppliers(db, scope, company, true).await)?;
            }
            let people = [Some(created_by), created_imp, dec_actor, dec_imp];
            self.people = self
                .core
                .resolve_users(db, scope, people.into_iter().flatten())
                .await?;
        } else {
            self.actions.prune(&[]);
        }
        self.actions
            .fill_currencies(db, scope, self.request.as_slice(), &self.suppliers)
            .await?;
        if !self.can_manage {
            self.editing = None;
        }
        let fields = self
            .request
            .as_ref()
            .map(|request| request.custom_fields.clone());
        self.custom_line = if let Some(fields) = fields {
            let definitions = crate::custom::definitions(db, scope, crate::custom::REQUEST).await?;
            crate::custom::inline(&fields, &definitions)
        } else {
            String::new()
        };
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = render(&BackLink {
            href: REQUESTS_PATH,
            title: "Back to purchase requests",
            ..BackLink::default()
        })?;
        let mut header_actions = Html::EMPTY;
        if let Some(approval_id) = self.request.as_ref().and_then(|r| r.approval_request_id) {
            let approval_btn = render(&Button {
                href: &format!("/workflow/approvals/{approval_id}"),
                body: Html::text("Open approval"),
                ..Button::default()
            })?;
            header_actions.push(&approval_btn);
        }
        if self.can_manage
            && self
                .request
                .as_ref()
                .is_some_and(|r| r.status == RequestStatus::Draft)
        {
            header_actions.push(&render(&Button {
                id: "edit-request",
                event: "edit_request",
                button_type: "button",
                body: Html::text("Edit"),
                ..Button::default()
            })?);
        }
        header_actions.push(&back);
        let missing = render(
            &EmptyState::missing(
                "This purchase request is not available.",
                "It may belong to another company, or the link is out of date.",
            )
            .id("request-missing")
            .action(render(&Button {
                href: REQUESTS_PATH,
                body: Html::text("Back to purchase requests"),
                ..Button::default()
            })?),
        )?;
        let Some(request) = &self.request else {
            return View {
                flash: self.flash.map(),
                request: None,
                back: header_actions,
                facts: Html::EMPTY,
                lines: Html::EMPTY,
                attachments: Html::EMPTY,
                actions: Html::EMPTY,
                dialog: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let custom = self.custom_line.clone();
        let mut items = vec![
            ("Status", status_label(request.status.as_str())),
            (
                "Requested by",
                super::actor_label(
                    &self.people,
                    request.created_by_user_id,
                    request.created_by_impersonator_id,
                ),
            ),
            (
                "Needed by",
                request
                    .needed_on
                    .as_deref()
                    .map_or_else(|| "—".into(), |d| super::format_date(&self.display, d)),
            ),
            (
                "Justification",
                request.justification.clone().unwrap_or_else(|| "—".into()),
            ),
        ];
        if let Some(cat) = &request.category {
            items.push(("Category", cat.clone()));
        }
        if let Some(curr) = &request.currency_code {
            items.push((
                "Estimated total",
                format!(
                    "{} {curr}",
                    bilibi_locale::money(request.estimated_total(), request.minor_units)
                ),
            ));
        }
        if let Some(shown) = decision(request) {
            items.push((
                shown.title,
                super::actor_label(&self.people, shown.user_id, shown.impersonator_id),
            ));
            if let Some(reason) = shown.reason {
                items.push(("Reason", reason.to_owned()));
            }
        }
        if request.status == RequestStatus::Submitted && request.approval_request_id.is_some() {
            items.push(("Approval", "Waiting for approval".into()));
        }
        if !custom.is_empty() {
            items.push(("Custom fields", custom));
        }
        let facts = render(&Facts {
            id: "request-facts",
            items: items
                .into_iter()
                .map(|(title, value)| Fact {
                    title,
                    value: Html::text(&value),
                    ..Fact::default()
                })
                .collect(),
        })?;
        let columns = ListColumns::mount(
            "request-lines-table",
            columns(
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("unit", "Unit"),
                    ("estimated_unit_price", "Est. unit price"),
                    ("item", "Item reference"),
                ],
                &["quantity", "estimated_unit_price"],
            ),
        )
        .map_err(|_| Error::Internal)?;
        let list = ListState::parse(
            &HashMap::new(),
            ListSpec::default().shared().expect("request lines"),
        )
        .map_err(|_| Error::Internal)?;
        let rows = request
            .lines
            .iter()
            .map(|line: &RequestLine| {
                Ok(FlexRow::new(line.id.to_string())
                    .slot("number", Html::text(&line.line_number.to_string()))
                    .slot("description", Html::text(&line.description))
                    .slot(
                        "quantity",
                        Html::text(&bilibi_locale::quantity(line.quantity)),
                    )
                    .slot("unit", Html::text(&line.unit))
                    .slot(
                        "estimated_unit_price",
                        Html::text(
                            &line
                                .estimated_unit_price
                                .map(super::format_price)
                                .unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .slot(
                        "item",
                        Html::text(line.external_item_ref.as_deref().unwrap_or("—")),
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let lines = table(
            "request-lines-table",
            "Request lines",
            "request_lines_grid",
            &columns,
            &list,
            rows,
            false,
            EmptyState::missing("No lines yet", ""),
        )?;
        let editable = request.status == RequestStatus::Draft && self.can_manage;
        let attachments = attachments::card(
            "request",
            &request.files,
            &self.file_states,
            &self.uploads,
            editable,
        )?;
        View {
            flash: self.flash.map(),
            request: self.request.as_ref(),
            back: header_actions,
            facts,
            lines,
            attachments,
            actions: self
                .actions
                .controls(request, &self.suppliers, true, false)?,
            dialog: match &self.editing {
                Some(draft) => draft.render(&self.flash, None)?,
                None => self.actions.dialog(
                    std::slice::from_ref(request),
                    &self.suppliers,
                    &self.flash,
                    false,
                )?,
            },
            missing,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

pub(super) fn address(id: i64) -> String {
    format!("{REQUESTS_PATH}/{id}")
}

pub(super) fn number_link(framed: bool, request: &Request) -> Result<Html> {
    let href = address(request.id);
    let id = request.id.to_string();
    render(&RecordLink {
        workspace: framed,
        kind: crate::MODULE,
        record_id: &id,
        href: &href,
        class: "text-link hover:underline",
        body: Html::text(&format!("PR #{}", request.request_number)),
    })
}

/// A status as a person reads it.
pub(super) fn status_label(status: &str) -> String {
    let words = status.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The badge tone a request status uses.
pub(super) fn status_kind(status: RequestStatus) -> bilibi_ui::BadgeKind {
    use bilibi_ui::BadgeKind;
    match status {
        RequestStatus::Draft => BadgeKind::Neutral,
        RequestStatus::Submitted => BadgeKind::Warning,
        RequestStatus::Approved => BadgeKind::Success,
        RequestStatus::Rejected | RequestStatus::Cancelled => BadgeKind::Danger,
    }
}

struct ShownDecision<'a> {
    title: &'static str,
    user_id: i64,
    impersonator_id: Option<i64>,
    reason: Option<&'a str>,
}

/// Who last confirmed or decided the request and what they did, from its history.
fn decision(request: &Request) -> Option<ShownDecision<'_>> {
    if request.status == RequestStatus::Approved && request.decided_by_user_id.is_none() {
        if let Some(event) = request
            .events
            .iter()
            .rev()
            .find(|event| event.to_status == RequestStatus::Approved)
        {
            return Some(ShownDecision {
                title: "Confirmed by",
                user_id: event.actor_user_id,
                impersonator_id: event.actor_impersonator_id,
                reason: event.reason.as_deref(),
            });
        }
        return request.submitted_by_user_id.map(|user_id| ShownDecision {
            title: "Confirmed by",
            user_id,
            impersonator_id: None,
            reason: None,
        });
    }
    let last = request.events.last()?;
    let title = match (last.from_status, last.to_status) {
        (Some(RequestStatus::Draft), RequestStatus::Approved) => "Confirmed by",
        (_, RequestStatus::Approved) => "Approved by",
        (_, RequestStatus::Rejected) => "Rejected by",
        (_, RequestStatus::Cancelled) => "Cancelled by",
        (Some(RequestStatus::Submitted), RequestStatus::Draft) => "Returned by",
        _ => return None,
    };
    Some(ShownDecision {
        title,
        user_id: last.actor_user_id,
        impersonator_id: last.actor_impersonator_id,
        reason: last.reason.as_deref(),
    })
}

impl RequestPage {
    /// Answers a redirect and its message after an order is drafted.
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &serde_json::Value,
    ) -> Result<Option<(String, String)>> {
        match super::text(payload, "type") {
            "clear-flash" => self
                .flash
                .clear(payload.get("key").and_then(serde_json::Value::as_str)),
            "request_lines_grid" => {}
            "dismiss" => self.actions.dismiss(),
            "close_request" => self.editing = None,
            kind @ ("edit_request"
            | "request_form"
            | "add_request_line"
            | "remove_request_line"
            | "paste_request_lines"
            | "update_request") => {
                let Some(request) = &self.request else {
                    return Err(Error::NotFound);
                };
                self.actions
                    .grant(db, scope, std::slice::from_ref(request), &mut self.flash)
                    .await?;
                if !self.actions.holds(request.company_id, MANAGE_REQUESTS) {
                    self.editing = None;
                    self.flash.forbidden("work on purchase requests");
                    return Ok(None);
                }
                if kind == "edit_request" {
                    if request.status == RequestStatus::Draft {
                        self.actions.dismiss();
                        self.editing = Some(RequestDraft::edit(db, scope, request).await?);
                    }
                    return Ok(None);
                }
                let Some(draft) = &mut self.editing else {
                    return Ok(None);
                };
                match kind {
                    "request_form" => draft.capture(payload),
                    "update_request" => {
                        draft.capture(payload);
                        let mut input = super::calls::request(request.company_id, &draft.input());
                        input["request_id"] = json!(request.id);
                        input["expected_revision"] = json!(draft.revision);
                        match super::calls::submit_fields(
                            db,
                            &self.core,
                            scope,
                            credential,
                            "update_request",
                            crate::agent_operations::requests::UPDATE,
                            input,
                        )
                        .await?
                        {
                            Ok(_) => {
                                self.editing = None;
                                self.flash.success("Draft purchase request saved.");
                                return Ok(None);
                            }
                            Err(fields) => {
                                self.flash.error(super::line_editor::refusal_text(&fields))
                            }
                        }
                    }
                    _ => draft.line_event(payload, &mut self.flash),
                }
                draft.refresh(db, scope).await?;
            }
            "attach_files" => {
                let Some(request) = &self.request else {
                    return Err(Error::NotFound);
                };
                self.actions
                    .grant(db, scope, std::slice::from_ref(request), &mut self.flash)
                    .await?;
                let company = request.company_id;
                let request_id = request.id;
                if !self.actions.holds(company, MANAGE_REQUESTS) {
                    self.flash.forbidden("work on purchase requests");
                    return Ok(None);
                }
                let count = self.uploads.ready(UPLOAD_FILES).len();
                if count == 0 {
                    self.flash.error("Choose a photo or file first.");
                    return Ok(None);
                }
                let outcome = {
                    let ready = self.uploads.ready(UPLOAD_FILES);
                    let refs: Vec<ContractFileRef<'_>> =
                        ready.iter().copied().map(Into::into).collect();
                    super::calls::submit_with_files(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "attach_files",
                        crate::agent_operations::requests::ATTACH_FILES,
                        json!({"company_id": company, "request_id": request_id}),
                        &refs,
                    )
                    .await?
                };
                match outcome {
                    Ok(_) => {
                        let _ = self.uploads.consume(UPLOAD_FILES);
                        self.flash.success(if count == 1 {
                            "1 file attached.".to_owned()
                        } else {
                            format!("{count} files attached.")
                        });
                    }
                    Err(message) => self.flash.error(message),
                }
            }
            "order_from_form" => {
                self.actions
                    .capture_order_form(payload, self.request.as_slice());
            }
            "submit" | "cancel" | "create_order" | "confirm" => {
                let Some(request) = &self.request else {
                    return Err(Error::NotFound);
                };
                return self
                    .actions
                    .event(
                        db,
                        &self.core,
                        scope,
                        credential,
                        payload,
                        std::slice::from_ref(request),
                        &mut self.flash,
                    )
                    .await;
            }
            _ => return Err(Error::Invalid),
        }
        Ok(None)
    }
}

impl LiveState<Scope, Error> for RequestPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let redirect = match request.input {
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
                _ => None,
            };
            self.load(request.db, request.scope).await?;
            let (redirect, flash) = redirect.map_or((None, None), |(path, message)| {
                (Some(path), Some((bilibi_ui::StatusKind::Success, message)))
            });
            Ok(LiveBody {
                html: self.render()?,
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }

    fn uploads(&mut self) -> Option<&mut Uploads> {
        Some(&mut self.uploads)
    }
}
