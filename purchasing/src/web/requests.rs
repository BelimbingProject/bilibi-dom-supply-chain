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
use super::lists::{browse_of, columns, paged_table, realign, with_pages, TwoLineCell};
use super::request_actions::RequestActions;
use super::{can, capabilities, or_empty, render, Core, Flash};
use crate::approvals::TO_APPROVE;
use crate::contributions::REQUESTS_PATH;
use crate::{
    ListPage, NewRequest, NewRequestLine, Request, RequestStatus, Supplier, APPROVE_REQUESTS,
    CONFIGURE, MANAGE_ORDERS, MANAGE_REQUESTS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, Button, ColumnsOutcome, EmptyState, Field, Filter, FlashMap, FlexRow, Html,
    InputKind, ListColumns, ListSpec, ListState, RowMode, SortDir, Tab, Tabs,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, LazyLock},
};

/// How many line rows the draft form offers (Bilimbi `Forms.line_rows/0`).
const LINE_ROWS: usize = 5;
const LINE_FIELDS: [(&str, &str, &str); 5] = [
    ("description", "Description", "description"),
    ("quantity", "Quantity", "quantity"),
    ("unit", "Unit", "unit"),
    (
        "estimated_unit_price",
        "Est. unit price",
        "estimated unit price",
    ),
    ("external_item_ref", "Item reference", "item reference"),
];
const TABS: [&str; 7] = [
    "all",
    TO_APPROVE,
    "draft",
    "submitted",
    "approved",
    "rejected",
    "cancelled",
];

/// The tab is Bilimbi's `status` query value, `all` by default; search,
/// sorting and paging run in SQL through `browse_requests`, newest number
/// first by default.
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    with_pages(ListSpec {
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
    })
    .shared()
    .expect("purchase request list spec")
});

#[derive(Template)]
#[template(path = "requests.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    header_fields: Vec<Field>,
    justification: Field,
    custom: Vec<Html>,
    lines: Vec<[Field; 5]>,
    company: Html,
    company_filter: Html,
    tabs: Html,
    requests: Html,
    dialog: Html,
}

pub(super) struct Requests {
    core: Arc<Core>,
    framed: bool,
    list: ListState,
    columns: ListColumns,
    rows_changed: bool,
    can_configure: bool,
    can_manage: bool,
    /// Whether the reader may approve in any company.
    approves: bool,
    creating: bool,
    actions: RequestActions,
    /// The draft form's header values and its line rows, as last posted.
    form: HashMap<String, String>,
    definitions: Vec<bilibi_custom_fields::Definition>,
    custom_controls: Vec<Html>,
    requests: Vec<Request>,
    total: i64,
    in_workflow: bool,
    suppliers: Vec<Supplier>,
    companies: Vec<super::CompanyName>,
    /// `None` when the request did not name `company`. `Some("")` lists every
    /// allowed company. Never stores company 0.
    company_query: Option<String>,
    company_search: String,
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
            can_configure: false,
            can_manage: false,
            approves: false,
            creating: false,
            actions: RequestActions::default(),
            form: HashMap::new(),
            definitions: Vec::new(),
            custom_controls: Vec::new(),
            requests: Vec::new(),
            total: 0,
            in_workflow: false,
            suppliers: Vec::new(),
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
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
        self.can_configure = granted.contains(CONFIGURE);
        self.can_manage = granted.contains(MANAGE_REQUESTS);
        let client = db.get().await?;
        self.approves = !crate::approvals::companies(&**client, scope, APPROVE_REQUESTS)
            .await?
            .is_empty();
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
        let mut page = self.page(db, scope, &listed).await?;
        if realign(&mut self.list, page.total) {
            page = self.page(db, scope, &listed).await?;
        }
        self.in_workflow = self.tab() == TO_APPROVE
            && page.total == 0
            && self.list.search.trim().is_empty()
            && self
                .core
                .purchasing
                .requests_in_workflow(db, scope, &listed)
                .await?;
        self.total = page.total;
        self.requests = page.rows;
        let owners: BTreeSet<i64> = self.requests.iter().map(|r| r.company_id).collect();
        self.actions.grant(db, scope, owners).await?;
        let orders = self
            .requests
            .iter()
            .any(|r| self.actions.holds(r.company_id, MANAGE_ORDERS));
        self.suppliers = if orders {
            or_empty(purchasing.list_suppliers_in(db, scope, &listed, true).await)?
        } else {
            Vec::new()
        };
        self.columns
            .load(&self.requests, |request| request.id.to_string());
        Ok(())
    }

    async fn page(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        companies: &[i64],
    ) -> Result<ListPage<Request>> {
        let purchasing = &self.core.purchasing;
        let browse = browse_of(&self.list);
        super::or_page(if self.tab() == TO_APPROVE {
            purchasing
                .browse_requests_to_approve(db, scope, companies, &browse)
                .await
        } else {
            let status = RequestStatus::parse(self.tab());
            purchasing
                .browse_requests(db, scope, companies, status, &browse)
                .await
        })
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
                    self.rows_changed = true;
                }
            }
            "page" => {
                self.list
                    .put_page(payload.get("page").and_then(Value::as_str));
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
                self.can_manage = can(db, &self.core, scope, MANAGE_REQUESTS).await?;
                self.rows_changed = false;
                if !self.can_manage {
                    self.creating = false;
                    self.flash.forbidden("work on purchase requests");
                } else {
                    self.creating = kind == "open_request";
                }
            }
            "dismiss" => {
                self.rows_changed = false;
                self.actions.dismiss();
            }
            // The capability is read again for every write event; the
            // shared operation checks it again when the write runs.
            "save_request" => {
                self.can_manage = can(db, &self.core, scope, MANAGE_REQUESTS).await?;
                if self.can_manage {
                    self.save(db, scope, credential, payload).await?;
                } else {
                    self.flash.forbidden("work on purchase requests");
                }
            }
            "submit" | "decide" | "cancel" | "create_order" | "confirm" => {
                self.redirect = self
                    .actions
                    .event(
                        db,
                        &self.core,
                        scope,
                        credential,
                        payload,
                        &self.requests,
                        &mut self.flash,
                    )
                    .await?;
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
        let form = crate::custom::capture_form(payload, "request[");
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
        let company_filter = super::list_toolbar(
            "request-filters",
            "request-search",
            "Search purchase requests",
            "Number or title",
            &self.list,
            &self.companies,
            self.company_query.as_deref().unwrap_or(""),
            &self.company_search,
        )?;
        let lines = (0..LINE_ROWS)
            .map(|row| {
                LINE_FIELDS.map(|(field, title, aria)| {
                    let control = Field::named(line_name(row, field))
                        .id(format!("request_lines_{row}_{field}"))
                        .label(title)
                        .aria_label(format!("Line {} {aria}", row + 1))
                        .value(value(&line_name(row, field)));
                    if matches!(field, "quantity" | "estimated_unit_price") {
                        control.attr("inputmode", "decimal")
                    } else {
                        control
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
                super::lists::create_action("open-request", "Purchase request", "open_request")?;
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
            dialog: self.actions.dialog(&self.requests)?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn tabs(&self) -> Result<Html> {
        // Only an approver has anything to approve.
        let shown: Vec<&str> = TABS
            .into_iter()
            .filter(|tab| *tab != TO_APPROVE || self.approves || self.tab() == TO_APPROVE)
            .collect();
        let hrefs: Vec<String> = shown
            .iter()
            .map(|tab| {
                let mut query = self.list.to_params();
                query.insert("status".to_owned(), (*tab).to_owned());
                query.remove("page");
                if let Some(company) = &self.company_query {
                    query.insert("company".to_owned(), company.clone());
                }
                params::address(REQUESTS_PATH, &query)
            })
            .collect();
        let ids: Vec<String> = shown
            .iter()
            .map(|tab| format!("request-tab-{tab}"))
            .collect();
        let tabs = shown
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
            class: "",
            tabs,
        })
    }

    fn table(&self) -> Result<Html> {
        let compact = self.columns.mode() == RowMode::Compact;
        let mut rows = Vec::with_capacity(self.requests.len());
        let mut any_actions = false;
        for request in &self.requests {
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
            row.actions = self.actions.controls(request, &self.suppliers, false)?;
            any_actions |= !row.actions.is_empty();
            rows.push(row);
        }
        let searching = !self.list.search.trim().is_empty();
        let reason = if searching {
            "Try a number, a title or a line description.".to_owned()
        } else if self.in_workflow {
            "Requests under approval rules are in Approvals.".to_owned()
        } else if self.tab() == TO_APPROVE {
            String::new()
        } else if self.tab() == "all" {
            "Requests you create appear here.".to_owned()
        } else {
            format!(
                "No request is {}.",
                super::request::status_label(self.tab()).to_lowercase()
            )
        };
        let approvals = if self.in_workflow {
            render(&Button {
                href: "/workflow/approvals",
                body: Html::text("Open Approvals"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        paged_table(
            "requests-table",
            "Purchase requests",
            "requests_grid",
            &self.columns,
            &self.list,
            rows,
            any_actions || self.can_manage,
            &["number", "status", "title"],
            self.total,
            EmptyState::missing(
                if searching {
                    "No purchase requests match this search."
                } else if self.in_workflow {
                    "Nothing to approve here."
                } else if self.tab() == TO_APPROVE {
                    "No purchase requests need your approval."
                } else {
                    "No purchase requests here"
                },
                reason,
            )
            .action(approvals),
        )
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
                    self.actions.dismiss();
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

fn line_name(row: usize, field: &str) -> String {
    format!("request[lines][{row}][{field}]")
}
