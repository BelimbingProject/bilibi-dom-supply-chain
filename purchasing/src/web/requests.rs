//! `/supply-chain/purchase-requests` (Bilimbi
//! `Purchasing.Web.RequestsLive`): the company's purchase requests by status
//! tab in a FlexTable, the draft form with five line rows, and per row the
//! actions its status allows: submit, approve or reject, cancel, and create
//! a draft order from an approved request. Viewing needs
//! `supply-chain.purchasing.view`; each write needs its own capability,
//! read again on every write event (and again on confirmation), and the
//! shared operation checks it once more. Submitting, deciding and cancelling
//! wait for the shared confirmation dialog, which acts on the action held on
//! the server.
use super::lists::{columns, sort, table, TwoLineCell};
use super::{capabilities, id, or_empty, render, text, Core, Flash};
use crate::agent_operations::requests::{APPROVE, CANCEL, REJECT, SUBMIT};
use crate::contributions::REQUESTS_PATH;
use crate::{
    NewRequest, NewRequestLine, OrderFromRequest, Request, RequestQuery, RequestStatus, Supplier,
    APPROVE_REQUESTS, CONFIGURE, MANAGE_ORDERS, MANAGE_REQUESTS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, Button, Choice, ColumnsOutcome, ConfirmDialog, EmptyState, Field, Filter,
    FlashMap, FlexRow, Html, InputKind, ListColumns, ListSpec, ListState, RowMode, SortDir, Tab,
    Tabs,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const DENIED: &str = "You do not have permission to work on purchase requests.";
/// How many line rows the draft form offers (Bilimbi `Forms.line_rows/0`).
const LINE_ROWS: usize = 5;
const LINE_FIELDS: [&str; 5] = [
    "description",
    "quantity",
    "unit",
    "estimated_unit_price",
    "external_item_ref",
];
const TABS: [&str; 6] = [
    "all",
    "draft",
    "submitted",
    "approved",
    "rejected",
    "cancelled",
];

/// The tab is Bilimbi's `status` query value, `all` by default; sorting is
/// on the columns Bilimbi shows, in memory over the facade's bounded list,
/// newest number first as the facade orders it.
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("title".into(), SortDir::Asc),
            ("lines".into(), SortDir::Desc),
            ("needed_by".into(), SortDir::Asc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("number".into()),
        filters: BTreeMap::from([("status".into(), Filter::one_of(&TABS, "all"))]),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("purchase request list spec")
});

/// A write that waits for confirmation, with the reason typed beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Submit,
    Approve,
    Reject,
    Cancel,
}
struct Pending {
    action: Action,
    request_id: i64,
    reason: String,
    revision: Option<String>,
}

#[derive(Template)]
#[template(path = "requests.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    header_fields: Vec<Field>,
    justification: Field,
    custom: Vec<Field>,
    lines: Vec<[Field; 5]>,
    company: Html,
    company_filter: Html,
    tabs: Html,
    requests: Html,
    dialog: Html,
}

/// The controls of one row: what its status allows the reader to do. Each
/// form is its fields in order, then its submit button. Approving and
/// rejecting are two forms, each with its reason, because the live
/// transport posts a form's values without the button that submitted it.
#[derive(Template)]
#[template(path = "request_actions.html")]
struct Actions {
    id: i64,
    submit: Html,
    approve: Vec<Field>,
    reject: Vec<Field>,
    order: Vec<Field>,
    cancel: Vec<Field>,
}

pub(super) struct Requests {
    core: Arc<Core>,
    framed: bool,
    list: ListState,
    columns: ListColumns,
    rows_changed: bool,
    can_manage: bool,
    can_configure: bool,
    creating: bool,
    can_approve: bool,
    can_order: bool,
    /// The draft form's header values and its line rows, as last posted.
    form: HashMap<String, String>,
    definitions: Vec<bilibi_custom_fields::Definition>,
    custom_controls: Vec<Field>,
    requests: Vec<Request>,
    suppliers: Vec<Supplier>,
    companies: Vec<super::CompanyName>,
    /// `None` when the request did not name `company`. `Some("")` lists every
    /// allowed company. Never stores company 0.
    company_query: Option<String>,
    company_search: String,
    pending: Option<Pending>,
    flash: Flash,
    redirect: Option<(String, String)>,
}

fn parse(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)
}

impl Requests {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        let columns = ListColumns::mount(
            "requests-table",
            columns(
                &[
                    ("company", "Company"),
                    ("number", "Number"),
                    ("title", "Title"),
                    ("lines", "Lines"),
                    ("needed_by", "Needed by"),
                    ("status", "Status"),
                ],
                &[],
            ),
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            core,
            framed,
            list: parse(query)?,
            columns,
            rows_changed: true,
            can_manage: false,
            can_configure: false,
            creating: false,
            can_approve: false,
            can_order: false,
            form: HashMap::new(),
            definitions: Vec::new(),
            custom_controls: Vec::new(),
            requests: Vec::new(),
            suppliers: Vec::new(),
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            pending: None,
            flash: Flash::default(),
            redirect: None,
        })
    }

    fn tab(&self) -> &str {
        self.list
            .filters
            .get("status")
            .map_or("all", String::as_str)
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let granted = capabilities(db, &self.core, scope).await?;
        self.can_manage = granted.contains(MANAGE_REQUESTS);
        self.can_configure = granted.contains(CONFIGURE);
        self.can_approve = granted.contains(APPROVE_REQUESTS);
        self.can_order = granted.contains(MANAGE_ORDERS);
        (self.definitions, self.custom_controls) =
            crate::custom::request_form(db, scope, self.can_manage, &self.form).await?;
        let purchasing = &self.core.purchasing;
        let reached = super::reach(
            purchasing,
            db,
            scope,
            crate::VIEW,
            self.company_query.is_some(),
            self.company_query.as_deref().unwrap_or(""),
        )
        .await?;
        self.company_query = Some(
            reached
                .selected
                .map(|id| id.to_string())
                .unwrap_or_default(),
        );
        let listed = super::listed_ids(&reached);
        self.companies = reached.companies;
        if self.creating {
            super::ensure_form_company(
                &mut self.form,
                "request[company_id]",
                &self.companies,
                scope.current_company().map(|id| id.get()),
            );
        }
        if !self.rows_changed {
            return Ok(());
        }
        let query = RequestQuery {
            status: RequestStatus::parse(self.tab()),
            ..RequestQuery::default()
        };
        self.requests = or_empty(purchasing.list_requests_in(db, scope, &listed, query).await)?;
        self.suppliers = if self.can_order {
            or_empty(purchasing.list_suppliers_in(db, scope, &listed, true).await)?
        } else {
            Vec::new()
        };
        self.columns
            .load(&self.requests, |request| request.id.to_string());
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let kind = payload
            .get("type")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        match kind {
            "requests_grid" => {
                self.rows_changed = false;
                if let ColumnsOutcome::Sort(column) = self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                ) {
                    if !self.list.next_sort(&column) {
                        return Err(Error::Invalid);
                    }
                }
            }
            "clear-flash" => {
                self.rows_changed = false;
                self.flash.clear(payload.get("key").and_then(Value::as_str));
            }
            "filters" => {
                let posted = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(value) = posted.get("company") {
                    self.company_query = Some(value.clone());
                }
                if let Some(value) = posted.get("company_search") {
                    self.company_search = value.clone();
                }
                self.list.apply_filters(&posted);
            }
            "open_request" | "close_request" => {
                let granted = capabilities(db, &self.core, scope).await?;
                self.can_manage = granted.contains(MANAGE_REQUESTS);
                self.rows_changed = false;
                if !self.can_manage {
                    self.creating = false;
                    self.flash.error(DENIED);
                } else {
                    self.creating = kind == "open_request";
                }
            }
            "dismiss" => {
                self.rows_changed = false;
                self.pending = None;
            }
            "save_request" | "submit" | "decide" | "cancel" | "create_order" | "confirm" => {
                // The capability is read again for every write event; the
                // shared operation checks it again when the write runs.
                let granted = capabilities(db, &self.core, scope).await?;
                self.can_manage = granted.contains(MANAGE_REQUESTS);
                self.can_approve = granted.contains(APPROVE_REQUESTS);
                self.can_order = granted.contains(MANAGE_ORDERS);
                if self.permitted(kind) {
                    self.write(db, scope, credential, kind, payload).await?;
                } else {
                    self.flash.error(DENIED);
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn permitted(&self, kind: &str) -> bool {
        match kind {
            "save_request" | "submit" | "cancel" => self.can_manage,
            "decide" => self.can_approve,
            "create_order" => self.can_order,
            _ => match self.pending.as_ref().map(|pending| pending.action) {
                None => true,
                Some(Action::Submit | Action::Cancel) => self.can_manage,
                Some(Action::Approve | Action::Reject) => self.can_approve,
            },
        }
    }

    /// Holds a confirmed action until the dialog answers; a request the
    /// form no longer names is refused at once.
    fn hold(&mut self, action: Action, payload: &Value) {
        match id(payload, "request_id") {
            Some(request_id) => {
                let revision = if matches!(action, Action::Approve | Action::Reject) {
                    let Some(request) = self.requests.iter().find(|row| row.id == request_id)
                    else {
                        self.flash
                            .error("That purchase request is no longer available.");
                        return;
                    };
                    Some(crate::agent_operations::requests::revision(request))
                } else {
                    None
                };
                self.pending = Some(Pending {
                    action,
                    revision,
                    request_id,
                    reason: text(payload, "reason").to_owned(),
                })
            }
            None => self
                .flash
                .error("That purchase request is no longer available."),
        }
    }

    async fn write(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        match kind {
            "save_request" => self.save(db, scope, credential, payload).await?,
            "submit" => self.hold(Action::Submit, payload),
            "decide" => match text(payload, "decision") {
                "approve" => self.hold(Action::Approve, payload),
                "reject" => self.hold(Action::Reject, payload),
                _ => return Err(Error::Invalid),
            },
            "cancel" => self.hold(Action::Cancel, payload),
            "create_order" => self.create_order(db, scope, credential, payload).await?,
            "confirm" => {
                if let Some(pending) = self.pending.take() {
                    self.run(db, scope, credential, pending).await?;
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let form: HashMap<String, String> = payload
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| key.starts_with("request["))
            .filter_map(|(key, value)| {
                // The write validates codepoint limits. Dropping a long field here
                // would silently save an absent justification or line instead.
                let value = value.as_str()?;
                Some((key.clone(), value.to_owned()))
            })
            .take(160)
            .collect();
        let value = |key: &str| form.get(key).cloned().unwrap_or_default();
        // Rows without a description are ignored, as the form says.
        let lines = (0..LINE_ROWS)
            .map(|row| NewRequestLine {
                description: value(&line_name(row, "description")),
                external_item_ref: value(&line_name(row, "external_item_ref")),
                quantity: value(&line_name(row, "quantity")),
                unit: value(&line_name(row, "unit")),
                estimated_unit_price: value(&line_name(row, "estimated_unit_price")),
            })
            .filter(|line| !line.description.trim().is_empty())
            .collect();
        let request = NewRequest {
            title: value("request[title]"),
            justification: value("request[justification]"),
            needed_on: value("request[needed_on]"),
            currency_code: value("request[currency_code]"),
            category: value("request[category]"),
            lines,
            custom_fields: crate::custom::patch(&form, "request", &self.definitions),
        };
        let company = super::chosen_company(
            &self.companies,
            form.get("request[company_id]").map(String::as_str),
        );
        let Some(company) = company else {
            self.form = form;
            self.creating = true;
            super::missing_company(&mut self.flash);
            return Ok(());
        };
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "save_request",
            crate::agent_operations::requests::CREATE,
            super::calls::request(company, &request),
        )
        .await?
        {
            Ok(saved) => {
                self.form.clear();
                self.creating = false;
                self.flash.success(format!(
                    "Purchase request {} saved as a draft.",
                    saved.number("request_number")?
                ));
            }
            Err(message) => {
                self.form = form;
                self.creating = true;
                self.flash.error(message);
            }
        }
        Ok(())
    }

    async fn create_order(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let Some(request_id) = id(payload, "request_id") else {
            self.flash
                .error("That purchase request is no longer available.");
            return Ok(());
        };
        let order = OrderFromRequest {
            supplier_id: id(payload, "supplier_id"),
            currency_code: text(payload, "currency_code").to_owned(),
            ..OrderFromRequest::default()
        };
        let Some(company) = self.company_of(request_id) else {
            self.flash
                .error("That purchase request is no longer available.");
            return Ok(());
        };
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "create_order",
            crate::agent_operations::orders::CREATE_FROM_REQUEST,
            super::calls::from_request(company, request_id, &order),
        )
        .await?
        {
            Ok(saved) => {
                self.redirect = Some((
                    super::orders::address(saved.number("id")?),
                    format!(
                        "Purchase order {} drafted from the request.",
                        saved.number("order_number")?
                    ),
                ))
            }
            Err(message) => self.flash.error(message),
        }
        Ok(())
    }

    /// Runs a confirmed action; the operation authorizes it for the scope's
    /// actor and records who performed it.
    async fn run(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        pending: Pending,
    ) -> Result<()> {
        let id = pending.request_id;
        let Some(company) = self.company_of(id) else {
            self.flash
                .error("That purchase request is no longer available.");
            return Ok(());
        };
        let (contract, reason, message) = match pending.action {
            Action::Submit => (SUBMIT, None, "Request submitted for approval."),
            Action::Approve => (APPROVE, Some(pending.reason.as_str()), "Request approved."),
            Action::Reject => (REJECT, Some(pending.reason.as_str()), "Request rejected."),
            Action::Cancel => (CANCEL, Some(pending.reason.as_str()), "Request cancelled."),
        };
        let mut input = super::calls::action(company, "request_id", id, reason);
        if let Some(revision) = pending.revision {
            input["expected_revision"] = json!(revision);
        }
        match super::calls::submit(
            db, &self.core, scope, credential, "confirm", contract, input,
        )
        .await?
        {
            Ok(_) => self.flash.success(message),
            Err(refusal) => self.flash.error(refusal),
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let header_fields = vec![
            Field::in_form("request", "title")
                .label("Title")
                .required()
                .value(value("request[title]")),
            Field::in_form("request", "needed_on")
                .label("Needed by")
                .kind(InputKind::Date)
                .value(value("request[needed_on]")),
            Field::in_form("request", "currency_code")
                .label("Currency")
                .attr("maxlength", "3")
                .value(value("request[currency_code]")),
            Field::in_form("request", "category")
                .label("Category")
                .attr("maxlength", "100")
                .value(value("request[category]")),
        ];
        let justification = Field::in_form("request", "justification")
            .label("Justification")
            .kind(InputKind::Textarea)
            .value(value("request[justification]"));
        let company = super::company_combobox(
            "request-company",
            "request[company_id]",
            &self.companies,
            &value("request[company_id]"),
        )?;
        let company_filter = super::company_filter(
            "request-company-filter",
            &self.companies,
            self.company_query.as_deref().unwrap_or(""),
            &self.company_search,
        )?;
        let lines = (0..LINE_ROWS)
            .map(|row| {
                LINE_FIELDS.map(|field| {
                    let label = match field {
                        "external_item_ref" => "item reference",
                        "estimated_unit_price" => "estimated unit price",
                        other => other,
                    };
                    let control = Field::named(line_name(row, field))
                        .id(format!("request_lines_{row}_{field}"))
                        .aria_label(format!("Line {} {label}", row + 1))
                        .value(value(&line_name(row, field)));
                    match field {
                        "quantity" | "estimated_unit_price" => {
                            control.attr("inputmode", "decimal").wrapper_class("w-24")
                        }
                        "unit" => control.wrapper_class("w-24"),
                        _ => control.wrapper_class("w-full"),
                    }
                })
            })
            .collect();
        let mut actions = Html::EMPTY;
        if self.can_configure {
            let btn = render(&Button {
                id: "request-approval-rules",
                href: "/workflow/approval-rules",
                body: Html::text("Approval rules"),
                ..Button::default()
            })?;
            actions.push(&btn);
        }
        if self.can_manage {
            let create =
                super::lists::create_action("open-request", "purchase request", "open_request")?;
            actions.push(&create);
        }
        View {
            flash: self.flash.map(),
            actions,
            creating: self.creating,
            header_fields,
            justification,
            custom: self.custom_controls.clone(),
            lines,
            company,
            company_filter,
            tabs: self.tabs()?,
            requests: self.table()?,
            dialog: self.dialog()?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn tabs(&self) -> Result<Html> {
        let hrefs: Vec<String> = TABS
            .iter()
            .map(|tab| {
                let mut query = HashMap::from([("status".to_owned(), (*tab).to_owned())]);
                if let Some(company) = &self.company_query {
                    query.insert("company".to_owned(), company.clone());
                }
                params::address(REQUESTS_PATH, &query)
            })
            .collect();
        let ids: Vec<String> = TABS
            .iter()
            .map(|tab| format!("request-tab-{tab}"))
            .collect();
        let tabs = TABS
            .iter()
            .zip(&hrefs)
            .zip(&ids)
            .map(|((tab, href), id)| {
                let label = if *tab == "all" {
                    "All".to_owned()
                } else {
                    super::request::status_label(tab)
                };
                Tab {
                    id,
                    ..Tab::patch(href, &label, self.tab() == *tab)
                }
            })
            .collect();
        render(&Tabs {
            id: "request-tabs",
            label: "Request statuses",
            class: "mt-5",
            tabs,
        })
    }

    fn table(&self) -> Result<Html> {
        let compact = self.columns.mode() == RowMode::Compact;
        let mut requests: Vec<&Request> = self.requests.iter().collect();
        sort(
            &mut requests,
            &self.list,
            |a: &&Request, b: &&Request, column| match column {
                "company" => super::company_name(&self.companies, a.company_id)
                    .cmp(&super::company_name(&self.companies, b.company_id)),
                "title" => a.title.cmp(&b.title),
                "lines" => a.lines.len().cmp(&b.lines.len()),
                "needed_by" => a.needed_on.cmp(&b.needed_on),
                "status" => a.status.as_str().cmp(b.status.as_str()),
                _ => a.request_number.cmp(&b.request_number),
            },
        );
        let mut rows = Vec::with_capacity(requests.len());
        let mut any_actions = false;
        for request in requests {
            let title = render(&TwoLineCell {
                first: &request.title,
                second: request.decision_reason.as_deref().filter(|_| !compact),
            })?;
            let mut row = FlexRow::new(request.id.to_string())
                .slot(
                    "company",
                    Html::text(&super::company_name(&self.companies, request.company_id)),
                )
                .slot("number", super::request::number_link(self.framed, request)?)
                .slot("title", title)
                .slot("lines", Html::text(&request.lines.len().to_string()))
                .cell(
                    "needed_by",
                    super::date_cell(
                        &bilibi_datetime::DisplayContext::anonymous(),
                        request.needed_on.as_deref(),
                    ),
                )
                .slot(
                    "status",
                    render(&Badge::status(
                        super::request::status_kind(request.status),
                        &super::request::status_label(request.status.as_str()),
                    ))?,
                );
            row.actions = self.actions(request)?;
            any_actions |= !row.actions.is_empty();
            rows.push(row);
        }
        let reason = if self.tab() == "all" {
            "Requests you create appear here.".to_owned()
        } else {
            format!(
                "No request is {}.",
                super::request::status_label(self.tab()).to_lowercase()
            )
        };
        table(
            "requests-table",
            "Purchase requests",
            "requests_grid",
            &self.columns,
            &self.list,
            rows,
            any_actions || self.can_manage || self.can_approve || self.can_order,
            EmptyState::missing("No purchase requests here", reason),
        )
    }

    fn actions(&self, request: &Request) -> Result<Html> {
        use RequestStatus::{Approved, Draft, Submitted};
        let id = request.id;
        let status = request.status;
        let hidden = |form: &str, name: &str, value: String| {
            Field::named(name)
                .id(format!("{form}-{id}-{}", name.replace('_', "-")))
                .kind(InputKind::Hidden)
                .value(value)
        };
        let reason = |form: &str, label: &str, required: bool| {
            let mut field = Field::named("reason")
                .id(format!("{form}-{id}-reason"))
                .aria_label(label)
                .placeholder("Reason")
                .attr("maxlength", "500")
                .wrapper_class("w-40");
            if required {
                field = field.required();
            }
            field
        };
        let in_workflow = status == Submitted && request.approval_request_id.is_some();
        let submit = if self.can_manage && status == Draft {
            let value = id.to_string();
            render(&Button {
                id: &format!("request-submit-{id}"),
                button_type: "button",
                event: "submit",
                name: "request_id",
                value: &value,
                body: Html::text("Submit"),
                ..Button::default()
            })?
        } else if let Some(aid) = request.approval_request_id.filter(|_| status == Submitted) {
            render(&Button {
                id: &format!("request-approval-{id}"),
                href: &format!("/workflow/approvals/{aid}"),
                body: Html::text("Open approval"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let decision = |form: &str, decision: &str| {
            if self.can_approve && status == Submitted && !in_workflow {
                vec![
                    hidden(form, "request_id", id.to_string()),
                    hidden(form, "decision", decision.to_owned()),
                    reason(form, "Reason", decision == "reject"),
                ]
            } else {
                Vec::new()
            }
        };
        let approve = decision("decide", "approve");
        let reject = decision("reject", "reject");
        let order = if self.can_order && status == Approved {
            vec![
                hidden("order-from", "request_id", id.to_string()),
                Field::named("supplier_id")
                    .id(format!("order-from-{id}-supplier"))
                    .required()
                    .kind(InputKind::Select)
                    .aria_label("Supplier")
                    .prompt("Supplier…")
                    .options(
                        self.suppliers
                            .iter()
                            .filter(|supplier| supplier.company_id == request.company_id)
                            .map(|supplier| Choice::new(&supplier.name, supplier.id.to_string()))
                            .collect(),
                    )
                    .wrapper_class("w-40"),
                Field::named("currency_code")
                    .id(format!("order-from-{id}-currency"))
                    .required()
                    .aria_label("Currency")
                    .placeholder("Currency")
                    .attr("maxlength", "3")
                    .wrapper_class("w-24"),
            ]
        } else {
            Vec::new()
        };
        let cancel =
            if self.can_manage && matches!(status, Draft | Submitted | Approved) && !in_workflow {
                vec![
                    hidden("cancel", "request_id", id.to_string()),
                    reason("cancel", "Cancellation reason", true),
                ]
            } else {
                Vec::new()
            };
        if submit.is_empty() && approve.is_empty() && order.is_empty() && cancel.is_empty() {
            return Ok(Html::EMPTY);
        }
        render(&Actions {
            id,
            submit,
            approve,
            reject,
            order,
            cancel,
        })
    }

    fn dialog(&self) -> Result<Html> {
        let Some(pending) = &self.pending else {
            return Ok(Html::EMPTY);
        };
        let subject = self
            .requests
            .iter()
            .find(|request| request.id == pending.request_id)
            .map_or("This purchase request".to_owned(), |request| {
                format!("Purchase request {}", request.request_number)
            });
        let (consequence, detail, confirm, working) = match pending.action {
            Action::Submit => (
                format!("{subject} will be submitted for approval."),
                "Its title and lines are fixed from then on; an approver decides it.",
                "Submit",
                "Submitting…",
            ),
            Action::Approve => (
                format!("{subject} will be approved."),
                "The decision is recorded with your name and cannot be undone.",
                "Approve",
                "Approving…",
            ),
            Action::Reject => (
                format!("{subject} will be rejected."),
                "The requester sees your reason. This cannot be undone.",
                "Reject",
                "Rejecting…",
            ),
            Action::Cancel => (
                format!("{subject} will be cancelled."),
                "It keeps its number and history. This cannot be undone.",
                "Cancel request",
                "Cancelling…",
            ),
        };
        render(&ConfirmDialog {
            id: "request-confirm",
            consequence: &consequence,
            detail,
            confirm,
            working,
            confirm_event: "confirm",
            cancel_event: "dismiss",
        })
    }
}

impl LiveState<Scope, Error> for Requests {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    // Bilimbi's `handle_params`: another tab drops a held action.
                    self.company_query = values.get("company").cloned();
                    self.list = parse(values)?;
                    self.pending = None;
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
            }
            self.load(request.db, request.scope).await?;
            let (redirect, flash) = self
                .redirect
                .take()
                .map_or((None, None), |(path, message)| {
                    (Some(path), Some((bilibi_ui::StatusKind::Success, message)))
                });
            let mut query = self.list.to_params();
            if let Some(company) = &self.company_query {
                query.insert("company".into(), company.clone());
            }
            Ok(LiveBody {
                html: self.render()?,
                query,
                rows: self.requests.len(),
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }
}

impl Requests {
    fn company_of(&self, id: i64) -> Option<i64> {
        self.requests
            .iter()
            .find(|request| request.id == id)
            .map(|request| request.company_id)
            .filter(|company| *company > 0)
    }
}

fn line_name(row: usize, field: &str) -> String {
    format!("request[lines][{row}][{field}]")
}
