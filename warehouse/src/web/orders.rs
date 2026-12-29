//! Transfer orders list, In-transit view, New transfer order modal and Default
//! in-transit location modal.
use super::lists::{browse, columns};
use super::order_form::{
    build_header_fields, build_line_rows, build_new_order, company_select, read_draft_form,
    DraftLine, DraftLineRow,
};
use super::orders_view::{
    parse, render_in_transit_table, render_orders_table, status_choices, ListViewContext,
};
use super::{
    address, allowed_companies, capabilities, company_choices, or_page, pick_company, render, text,
    CompanyName, Core, Flash,
};
use crate::contributions::ORDERS_PATH;
use crate::{InTransitLot, TransferOrder, TransferStatus, CONFIGURE, MANAGE, VIEW};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, ButtonVariant, Choice, Cluster, ColumnsOutcome, Field, FilterToolbar, FlashMap,
    Html, ListColumns, ListState, StatusKind, Tab, Tabs, ToolbarControl,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

#[derive(Template)]
#[template(path = "orders.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    create_company: Html,
    create_fields: Vec<Field>,
    create_notes: Field,
    create_lines: Vec<DraftLineRow>,
    configuring: bool,
    settings_company: Html,
    settings_location: Field,
    tabs: Html,
    toolbar: Html,
    table: Html,
}

pub(super) struct Orders {
    core: Arc<Core>,
    list: ListState,
    order_columns: ListColumns,
    transit_columns: ListColumns,
    rows_changed: bool,
    can_manage: bool,
    can_configure: bool,
    framed: bool,
    display: DisplayContext,
    companies: Vec<CompanyName>,
    company_query: Option<String>,
    company_search: String,
    orders: Vec<TransferOrder>,
    orders_total: i64,
    in_transit: Vec<InTransitLot>,
    transit_total: i64,
    creating: bool,
    create_form: HashMap<String, String>,
    create_company: Option<i64>,
    create_company_search: String,
    create_lines: Vec<DraftLine>,
    configuring: bool,
    settings_company: Option<i64>,
    settings_location: String,
    flash: Flash,
    redirect: Option<(String, String)>,
}

impl Orders {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        Ok(Self {
            core,
            list: parse(query)?,
            order_columns: ListColumns::mount(
                "warehouse-orders-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Number"),
                        ("route", "Route"),
                        ("expected", "Expected ship"),
                        ("lines", "Lines"),
                        ("in_transit", "In transit"),
                        ("status", "Status"),
                    ],
                    &["lines", "in_transit"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            transit_columns: ListColumns::mount(
                "warehouse-in-transit-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Order"),
                        ("shipment", "Shipment"),
                        ("item", "Item"),
                        ("lot", "Lot"),
                        ("route", "Route"),
                        ("shipped", "Shipped"),
                        ("received", "Received"),
                        ("in_transit", "In transit"),
                    ],
                    &["shipped", "received", "in_transit"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            can_manage: false,
            can_configure: false,
            framed,
            display: DisplayContext::anonymous(),
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            orders: Vec::new(),
            orders_total: 0,
            in_transit: Vec::new(),
            transit_total: 0,
            creating: false,
            create_form: HashMap::new(),
            create_company: None,
            create_company_search: String::new(),
            create_lines: vec![DraftLine::default()],
            configuring: false,
            settings_company: None,
            settings_location: String::new(),
            flash: Flash::default(),
            redirect: None,
        })
    }

    fn view(&self) -> &str {
        self.list
            .filters
            .get("view")
            .map_or("orders", String::as_str)
    }

    fn status_filter(&self) -> &str {
        self.list
            .filters
            .get("status")
            .map_or("all", String::as_str)
    }

    fn writable_companies(&self) -> Vec<&CompanyName> {
        self.companies.iter().filter(|c| !c.archived).collect()
    }

    fn default_writable_company(&self) -> Option<i64> {
        if let Some(selected) = self
            .company_query
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0 && self.companies.iter().any(|c| c.id == *id && !c.archived))
        {
            return Some(selected);
        }
        let writable = self.writable_companies();
        if writable.len() == 1 {
            return Some(writable[0].id);
        }
        writable.first().map(|c| c.id)
    }

    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let grants = capabilities(db, scope).await?;
        self.can_manage = grants.contains(MANAGE);
        self.can_configure = grants.contains(CONFIGURE);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.grants(db, scope).await?;
        let client = db.get().await?;
        let locale = self
            .core
            .locales
            .resolve(&**client, scope, None)
            .await?
            .locale;
        self.display = self
            .core
            .display
            .display(&**client, scope, None, locale)
            .await?;
        if !self.rows_changed {
            return Ok(());
        }
        let w = &self.core.warehouse;
        self.companies = allowed_companies(w, db, scope, VIEW).await?;
        let allowed: Vec<i64> = self.companies.iter().map(|c| c.id).collect();
        let selected = pick_company(
            self.company_query.is_some(),
            self.company_query.as_deref().unwrap_or(""),
            scope.current_company().map(|id| id.get()),
            &allowed,
        );
        self.company_query = Some(selected.map(|id| id.to_string()).unwrap_or_default());
        let listed = match selected {
            Some(id) => vec![id],
            None => allowed,
        };
        let browse = browse(&self.list);
        if self.view() == "in_transit" {
            self.orders.clear();
            self.orders_total = 0;
            let transit = or_page(w.page_in_transit(db, scope, &listed, &browse).await)?;
            self.transit_total = transit.total;
            self.in_transit = transit.rows;
            self.transit_columns
                .load(&self.in_transit, |row| row.shipment_line_id.to_string());
        } else {
            self.in_transit.clear();
            self.transit_total = 0;
            let orders = or_page(
                w.page_transfer_orders(
                    db,
                    scope,
                    &listed,
                    TransferStatus::parse(self.status_filter()),
                    &browse,
                )
                .await,
            )?;
            self.orders_total = orders.total;
            self.orders = orders.rows;
            self.order_columns
                .load(&self.orders, |row| row.id.to_string());
        }
        Ok(())
    }

    async fn load_settings_location(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(company) = self.settings_company {
            match self
                .core
                .warehouse
                .get_in_transit_location(db, scope, company)
                .await
            {
                Ok(code) => self.settings_location = code.unwrap_or_default(),
                Err(Error::Forbidden | Error::NotFound) => self.settings_location.clear(),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "orders_grid" => {
                self.rows_changed = false;
                let cols = if self.view() == "in_transit" {
                    &mut self.transit_columns
                } else {
                    &mut self.order_columns
                };
                if let ColumnsOutcome::Sort(column) = cols.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                ) {
                    self.list.next_sort(&column);
                    self.rows_changed = true;
                }
            }
            "sort" => {
                if !self.list.next_sort(text(payload, "sort")) {
                    return Err(Error::Invalid);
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
                let posted =
                    params::form_values_checked(payload, FILTERS_FORM, params::FIELD_LIMIT)
                        .map_err(Error::refused)?;
                if let Some(value) = posted.get("company") {
                    self.company_query = Some(value.clone());
                }
                if let Some(value) = posted.get("company_search") {
                    self.company_search = value.clone();
                }
                self.list.apply_filters(&posted);
            }
            "clear_filters" => {
                self.list.apply_filters(&HashMap::from([
                    ("search".into(), String::new()),
                    ("status".into(), "all".into()),
                ]));
            }
            "open_order" => {
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("create transfer orders");
                    return Ok(());
                }
                self.creating = true;
                self.create_company = self.default_writable_company();
                self.create_company_search.clear();
                self.create_form.clear();
                self.create_lines = vec![DraftLine::default()];
            }
            "close_order" => {
                self.rows_changed = false;
                self.creating = false;
            }
            "order_form" => {
                self.rows_changed = false;
                read_draft_form(
                    payload,
                    "order",
                    &mut self.create_form,
                    &mut self.create_lines,
                    Some(&mut self.create_company),
                    Some(&mut self.create_company_search),
                )?;
            }
            "add_create_line" => {
                self.rows_changed = false;
                read_draft_form(
                    payload,
                    "order",
                    &mut self.create_form,
                    &mut self.create_lines,
                    Some(&mut self.create_company),
                    Some(&mut self.create_company_search),
                )?;
                if self.create_lines.len() < 50 {
                    self.create_lines.push(DraftLine::default());
                }
            }
            "remove_create_line" => {
                self.rows_changed = false;
                read_draft_form(
                    payload,
                    "order",
                    &mut self.create_form,
                    &mut self.create_lines,
                    Some(&mut self.create_company),
                    Some(&mut self.create_company_search),
                )?;
                if self.create_lines.len() > 1 {
                    if let Ok(idx) = text(payload, "value").parse::<usize>() {
                        if idx < self.create_lines.len() {
                            self.create_lines.remove(idx);
                        }
                    }
                }
            }
            "save_order" => {
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("create transfer orders");
                    return Ok(());
                }
                read_draft_form(
                    payload,
                    "order",
                    &mut self.create_form,
                    &mut self.create_lines,
                    Some(&mut self.create_company),
                    Some(&mut self.create_company_search),
                )?;
                let Some(company) = self
                    .create_company
                    .filter(|id| self.companies.iter().any(|c| c.id == *id && !c.archived))
                else {
                    self.flash.error("Choose a company first.");
                    return Ok(());
                };
                let input = build_new_order(&self.create_form, &self.create_lines);
                match super::calls::submit(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "save_order",
                    crate::agent::CREATE,
                    super::calls::create(company, &input),
                )
                .await?
                {
                    Ok(saved) => {
                        let id = saved.number("id")?;
                        let number = saved.number("transfer_number")?;
                        self.creating = false;
                        self.redirect = Some((
                            address(id),
                            format!("Transfer order {number} saved as a draft."),
                        ));
                    }
                    Err(message) => self.flash.error(message),
                }
            }
            "open_settings" => {
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.forbidden("configure warehouse settings");
                    return Ok(());
                }
                self.configuring = true;
                self.settings_company = self.default_writable_company();
                self.load_settings_location(db, scope).await?;
            }
            "close_settings" => {
                self.rows_changed = false;
                self.configuring = false;
            }
            "settings_form" => {
                self.rows_changed = false;
                let values = params::form_values_checked(payload, "settings", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(id) = values
                    .get("company_id")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|id| *id > 0 && Some(*id) != self.settings_company)
                {
                    self.settings_company = Some(id);
                    self.load_settings_location(db, scope).await?;
                } else if let Some(code) = values.get("in_transit_location_code") {
                    self.settings_location = code.clone();
                }
            }
            "save_settings" => {
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.forbidden("configure warehouse settings");
                    return Ok(());
                }
                let values = params::form_values_checked(payload, "settings", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(id) = values
                    .get("company_id")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                {
                    self.settings_company = Some(id);
                }
                if let Some(code) = values.get("in_transit_location_code") {
                    self.settings_location = code.clone();
                }
                let Some(company) = self
                    .settings_company
                    .filter(|id| self.companies.iter().any(|c| c.id == *id && !c.archived))
                else {
                    self.flash.error("Choose a company first.");
                    return Ok(());
                };
                match super::calls::submit(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "save_settings",
                    crate::agent::CONFIGURE_KEY,
                    super::calls::configure(company, &self.settings_location),
                )
                .await?
                {
                    Ok(saved) => {
                        let msg = match saved.text_opt("in_transit_location_code") {
                            Some(code) => format!("Default in-transit location set to {code}."),
                            None => "Default in-transit location cleared.".into(),
                        };
                        self.configuring = false;
                        self.flash.success(msg);
                    }
                    Err(message) => self.flash.error(message),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    pub(super) fn render(&mut self) -> Result<String> {
        let writable: Vec<&CompanyName> = self.companies.iter().filter(|c| !c.archived).collect();
        let mut action_parts = Vec::new();
        if self.can_configure && !writable.is_empty() {
            action_parts.push(render(&Button {
                id: "open-warehouse-settings",
                button_type: "button",
                event: "open_settings",
                body: Html::text("In-transit location"),
                ..Button::default()
            })?);
        }
        if self.can_manage && !writable.is_empty() {
            action_parts.push(render(&Button {
                id: "open-transfer-order",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "open_order",
                body: Html::text("New transfer order"),
                ..Button::default()
            })?);
        }
        let actions = render(&Cluster {
            parts: action_parts,
        })?;

        let view_href = |view: &str| {
            let mut query = HashMap::from([("view".into(), view.into())]);
            if let Some(company) = &self.company_query {
                query.insert("company".into(), company.clone());
            }
            params::address(ORDERS_PATH, &query)
        };
        let orders_href = view_href("orders");
        let transit_href = view_href("in_transit");
        let tabs = render(&Tabs {
            id: "warehouse-view-tabs",
            label: "Warehouse views",
            class: "mt-5",
            tabs: vec![
                Tab {
                    id: "warehouse-tab-orders",
                    ..Tab::patch(&orders_href, "All orders", self.view() == "orders")
                },
                Tab {
                    id: "warehouse-tab-in-transit",
                    ..Tab::patch(&transit_href, "In transit", self.view() == "in_transit")
                },
            ],
        })?;

        let form = self.list.filters_form();
        let mut controls = vec![ToolbarControl::search(
            "warehouse-search",
            "search",
            "Search transfer orders",
            form.get("search").map_or("", String::as_str),
            if self.view() == "in_transit" {
                "Search order, item, lot or location…"
            } else {
                "Search number, location or reference…"
            },
        )];
        if self.view() == "orders" {
            controls.push(ToolbarControl::select(
                "warehouse-status-filter",
                "status",
                "Status",
                form.get("status").map_or("all", String::as_str),
                status_choices(),
            ));
        }
        if self.companies.len() > 1 {
            let selected = self.company_query.as_deref().unwrap_or("");
            let picked = self
                .companies
                .iter()
                .find(|c| c.id.to_string() == selected)
                .map(|c| Choice::new(&c.name, selected))
                .unwrap_or_else(|| Choice::new("All companies", ""));
            controls.push(ToolbarControl::combobox(
                "warehouse-company-filter",
                "company",
                "Company",
                &picked,
                "",
                &self.company_search,
                company_choices(
                    &self.companies,
                    &self.company_search,
                    picked.value.parse().ok(),
                    false,
                    true,
                ),
            ));
        }
        let toolbar = render(&FilterToolbar::new("warehouse-filters", controls))?;

        let needle = self.list.search.trim().to_lowercase();
        let view = self.view().to_owned();
        let status_filter = self.status_filter().to_owned();
        let has_writable_company = !writable.is_empty();
        let companies = &self.companies;
        let company_lookup = |id: i64| {
            companies
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.name.as_str())
                .unwrap_or("")
        };
        let table = {
            let mut ctx = ListViewContext {
                list: &mut self.list,
                display: &self.display,
                framed: self.framed,
                needle: &needle,
                status_filter: &status_filter,
                can_manage: self.can_manage,
                has_writable_company,
                company_name: &company_lookup,
            };
            if view == "in_transit" {
                render_in_transit_table(
                    &mut ctx,
                    &self.transit_columns,
                    &self.in_transit,
                    u64::try_from(self.transit_total.max(0)).unwrap_or(0),
                )?
            } else {
                render_orders_table(
                    &mut ctx,
                    &self.order_columns,
                    &self.orders,
                    u64::try_from(self.orders_total.max(0)).unwrap_or(0),
                )?
            }
        };

        let create_company =
            company_select("order", "order-company-id", &writable, self.create_company)?;
        let (create_fields, create_notes) =
            build_header_fields("order", "order", &self.create_form);
        let create_lines = build_line_rows("order", "order", &self.create_lines);
        let settings_company = company_select(
            "settings",
            "settings-company-id",
            &writable,
            self.settings_company,
        )?;
        let settings_location = Field::in_form("settings", "in_transit_location_code")
            .id("settings-in-transit-location")
            .label("In-transit location code")
            .placeholder("IN-TRANSIT")
            .hint("Leave blank to clear the default.")
            .value(&self.settings_location);

        View {
            flash: self.flash.map(),
            actions,
            creating: self.creating,
            create_company,
            create_fields,
            create_notes,
            create_lines,
            configuring: self.configuring,
            settings_company,
            settings_location,
            tabs,
            toolbar,
            table,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for Orders {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.list = parse(values)?;
                    if let Some(company) = values.get("company") {
                        self.company_query = Some(company.clone());
                    }
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?;
                }
            }
            if let Some((to, message)) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(to),
                    flash: Some((StatusKind::Success, message)),
                    ..LiveBody::default()
                });
            }
            self.load(request.db, request.scope).await?;
            let html = self.render()?;
            let mut query = self.list.to_params();
            if let Some(company) = &self.company_query {
                if !company.is_empty() {
                    query.insert("company".into(), company.clone());
                } else {
                    query.remove("company");
                }
            }
            Ok(LiveBody {
                html,
                query,
                rows: if self.view() == "in_transit" {
                    self.in_transit.len()
                } else {
                    self.orders.len()
                },
                ..LiveBody::default()
            })
        })
    }
}
