//! Picking lists list page (`/supply-chain/picking-lists`), Confirmed sales orders tab,
//! New picking list modal and Default picking location modal.
use super::calls;
use super::lists::columns;
use super::order_form::company_select;
use super::picking_forms::{
    build_pick_line_rows, build_picking_header_fields, picking_lines_json, read_picking_draft_form,
    DraftPickLine, DraftPickLineRow,
};
use super::picking_so_modal::{
    confirm_from_sales_order, start_from_sales_order, PendingSalesOrderPick, SalesOrderPickModal,
    SalesOrderPickOutcome,
};
use super::picking_view::{
    parse_picking_lists_state, render_picking_lists_table, render_sales_orders_table,
};
use super::{
    allowed_companies, capabilities, company_choices, or_empty, pick_company, picking_address,
    render, text, CompanyName, Core, Flash,
};
use crate::picking_contributions::PICKING_LISTS_PATH;
use crate::{
    ConfirmedSalesOrder, PickingList, PickingListQuery, PickingStatus, SalesOrderQuery, CONFIGURE,
    PICKING_MANAGE, VIEW,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, ButtonVariant, Choice, Cluster, ColumnsOutcome, Field, FilterToolbar, FlashMap,
    Html, ListColumns, ListState, StatusKind, Tab, Tabs, ToolbarControl,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

const DENIED_CREATE: &str = "You do not have permission to create picking lists.";
const DENIED_CONFIG: &str = "You do not have permission to configure warehouse settings.";

#[derive(Template)]
#[template(path = "picking_lists.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    create_company: Html,
    create_fields: Vec<Field>,
    create_notes: Field,
    create_lines: Vec<DraftPickLineRow>,
    configuring: bool,
    settings_company: Html,
    settings_location: Field,
    pick_so: SalesOrderPickModal,
    tabs: Html,
    toolbar: Html,
    table: Html,
}

pub(super) struct PickingLists {
    core: Arc<Core>,
    list: ListState,
    list_columns: ListColumns,
    order_columns: ListColumns,
    rows_changed: bool,
    can_manage: bool,
    can_configure: bool,
    framed: bool,
    companies: Vec<CompanyName>,
    company_query: Option<String>,
    company_search: String,
    picking_lists: Vec<PickingList>,
    sales_orders: Vec<ConfirmedSalesOrder>,
    creating: bool,
    create_form: HashMap<String, String>,
    create_company: Option<i64>,
    create_lines: Vec<DraftPickLine>,
    configuring: bool,
    settings_company: Option<i64>,
    settings_location: String,
    pending_so_pick: Option<PendingSalesOrderPick>,
    flash: Flash,
    redirect: Option<(String, String)>,
}

impl PickingLists {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        Ok(Self {
            core,
            list: parse_picking_lists_state(query)?,
            list_columns: ListColumns::mount(
                "warehouse-picking-lists-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Number"),
                        ("warehouse", "Warehouse"),
                        ("sales_order", "Sales order"),
                        ("lines", "Lines"),
                        ("progress", "Picked"),
                        ("status", "Status"),
                    ],
                    &["lines", "progress"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            order_columns: ListColumns::mount(
                "warehouse-confirmed-sales-orders-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("order", "Sales order"),
                        ("customer", "Customer"),
                        ("lines", "Lines"),
                        ("open_qty", "Open qty"),
                    ],
                    &["lines", "open_qty"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            can_manage: false,
            can_configure: false,
            framed,
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            picking_lists: Vec::new(),
            sales_orders: Vec::new(),
            creating: false,
            create_form: HashMap::new(),
            create_company: None,
            create_lines: vec![DraftPickLine::default()],
            configuring: false,
            settings_company: None,
            settings_location: String::new(),
            pending_so_pick: None,
            flash: Flash::default(),
            redirect: None,
        })
    }

    fn tab(&self) -> &str {
        self.list.filters.get("tab").map_or("lists", String::as_str)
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
        writable.first().map(|c| c.id)
    }

    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let caps = capabilities(db, scope).await?;
        self.can_manage = caps.contains(PICKING_MANAGE);
        self.can_configure = caps.contains(CONFIGURE);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.grants(db, scope).await?;
        if !self.rows_changed {
            return Ok(());
        }
        self.companies = allowed_companies(&self.core.warehouse, db, scope, VIEW).await?;
        let allowed: Vec<i64> = self.companies.iter().map(|c| c.id).collect();
        let selected = pick_company(
            self.company_query.is_some(),
            self.company_query.as_deref().unwrap_or(""),
            scope.current_company().map(|c| c.get()),
            &allowed,
        );
        self.company_query = Some(selected.map(|id| id.to_string()).unwrap_or_default());
        let listed = match selected {
            Some(id) => vec![id],
            None => allowed,
        };
        let status = PickingStatus::parse(self.status_filter());
        self.picking_lists = or_empty(
            self.core
                .warehouse
                .list_picking_lists_in(
                    db,
                    scope,
                    &listed,
                    PickingListQuery {
                        status,
                        limit: crate::MAX_LIMIT,
                    },
                )
                .await,
        )?;
        self.sales_orders = or_empty(
            self.core
                .warehouse
                .list_confirmed_sales_orders_in(
                    db,
                    scope,
                    &listed,
                    SalesOrderQuery {
                        open_only: true,
                        limit: crate::MAX_LIMIT,
                    },
                )
                .await,
        )?;
        if self.tab() == "orders" {
            self.order_columns
                .load(&self.sales_orders, |o| o.id.to_string());
        } else {
            self.list_columns
                .load(&self.picking_lists, |p| p.id.to_string());
        }
        if self
            .create_company
            .is_none_or(|id| !self.companies.iter().any(|c| c.id == id && !c.archived))
        {
            self.create_company = self.default_writable_company();
        }
        if self
            .settings_company
            .is_none_or(|id| !self.companies.iter().any(|c| c.id == id && !c.archived))
        {
            self.settings_company = self.default_writable_company();
        }
        Ok(())
    }

    pub(super) fn render(&mut self) -> Result<String> {
        let mut header_buttons = Vec::new();
        if self.can_configure {
            header_buttons.push(render(&Button {
                id: "open-picking-settings",
                button_type: "button",
                event: "open_settings",
                body: Html::text("Default picking location"),
                ..Button::default()
            })?);
        }
        if self.can_manage {
            header_buttons.push(render(&Button {
                id: "new-picking-list",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "open_picking",
                body: Html::text("New picking list"),
                ..Button::default()
            })?);
        }
        let actions = render(&Cluster {
            parts: header_buttons,
        })?;

        let lists_addr = format!("{PICKING_LISTS_PATH}?tab=lists");
        let orders_addr = format!("{PICKING_LISTS_PATH}?tab=orders");
        let tabs = render(&Tabs {
            id: "picking-lists-tabs",
            label: "Picking views",
            class: "mt-5",
            tabs: vec![
                Tab {
                    id: "picking-tab-lists",
                    count: self.picking_lists.len().to_string(),
                    ..Tab::patch(&lists_addr, "All lists", self.tab() == "lists")
                },
                Tab {
                    id: "picking-tab-orders",
                    count: self.sales_orders.len().to_string(),
                    ..Tab::patch(
                        &orders_addr,
                        "Confirmed sales orders",
                        self.tab() == "orders",
                    )
                },
            ],
        })?;

        let form = self.list.filters_form();
        let mut controls = vec![ToolbarControl::search(
            "picking-search",
            "search",
            "Search picking lists",
            form.get("search").map_or("", String::as_str),
            "Search picking lists…",
        )];
        if self.tab() == "lists" {
            controls.push(ToolbarControl::select(
                "picking-status-filter",
                "status",
                "Status",
                form.get("status").map_or("all", String::as_str),
                vec![
                    Choice::new("All statuses", "all"),
                    Choice::new("Draft", "draft"),
                    Choice::new("In progress", "in_progress"),
                    Choice::new("Picked", "picked"),
                    Choice::new("Packed", "packed"),
                    Choice::new("Cancelled", "cancelled"),
                ],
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
                "picking-company-filter",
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
        let toolbar = render(&FilterToolbar::new("picking-filters", controls))?;

        let needle = self.list.search.trim().to_lowercase();
        let companies = &self.companies;
        let company_lookup = |id: i64| {
            companies
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.name.clone())
                .unwrap_or_default()
        };
        let table = if self.tab() == "orders" {
            render_sales_orders_table(
                &mut self.list,
                &self.order_columns,
                &self.sales_orders,
                &needle,
                self.can_manage,
                company_lookup,
            )?
        } else {
            render_picking_lists_table(
                &mut self.list,
                &self.list_columns,
                &self.picking_lists,
                &needle,
                self.framed,
                company_lookup,
            )?
        };

        let writable = self.writable_companies();
        let create_company = company_select(
            "picking",
            "picking-company-id",
            &writable,
            self.create_company,
        )?;
        let (create_fields, create_notes) =
            build_picking_header_fields("picking", "pick-create", &self.create_form, true);
        let create_lines = build_pick_line_rows("picking", "pick-create", &self.create_lines);
        let settings_company = company_select(
            "settings",
            "picking-settings-company-id",
            &writable,
            self.settings_company,
        )?;
        let settings_location = Field::in_form("settings", "default_picking_location_code")
            .id("picking-settings-location")
            .label("Default picking location code")
            .placeholder("MAIN-WH")
            .hint("Leave blank to clear the default.")
            .value(&self.settings_location);

        let pick_so = self
            .pending_so_pick
            .as_ref()
            .map(|pending| pending.build_view(self.can_configure))
            .unwrap_or_else(SalesOrderPickModal::closed);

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
            pick_so,
            tabs,
            toolbar,
            table,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "clear-flash" | "dismiss_flash" => {
                self.rows_changed = false;
                self.flash.clear(
                    payload
                        .get("key")
                        .or_else(|| payload.get("kind"))
                        .and_then(Value::as_str),
                );
            }
            "filters" | "filter" => {
                let values =
                    params::form_values_checked(payload, FILTERS_FORM, params::FIELD_LIMIT)
                        .map_err(Error::refused)?;
                if let Some(c) = values.get("company") {
                    self.company_query = Some(c.clone());
                }
                if let Some(s) = values.get("company_search") {
                    self.company_search = s.clone();
                }
                self.list.apply_filters(&values);
            }
            "sort" => {
                self.rows_changed = false;
                let _ = self.list.next_sort(text(payload, "sort"));
            }
            "page" => {
                self.rows_changed = false;
                self.list
                    .put_page(payload.get("page").and_then(Value::as_str));
            }
            "picking_grid" => {
                self.rows_changed = false;
                let values = params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let cols = if self.tab() == "orders" {
                    &mut self.order_columns
                } else {
                    &mut self.list_columns
                };
                if let ColumnsOutcome::Sort(c) = cols.handle(&values) {
                    self.list.next_sort(&c);
                }
            }
            "open_picking" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_CREATE);
                } else {
                    self.creating = true;
                    if self
                        .create_company
                        .is_none_or(|id| !self.companies.iter().any(|c| c.id == id && !c.archived))
                    {
                        self.create_company = self.default_writable_company();
                    }
                    self.create_form.clear();
                    if let Some(cid) = self.create_company {
                        if let Ok(Some(loc)) = self
                            .core
                            .warehouse
                            .get_default_picking_location(db, scope, cid)
                            .await
                        {
                            self.create_form
                                .insert("warehouse_location_code".into(), loc);
                        }
                    }
                    self.create_lines = vec![DraftPickLine::default()];
                }
            }
            "close_picking" => self.creating = false,
            "picking_form" => {
                read_picking_draft_form(
                    payload,
                    "picking",
                    &mut self.create_form,
                    &mut self.create_lines,
                    Some(&mut self.create_company),
                );
                self.rows_changed = false;
            }
            "add_create_line" => {
                self.create_lines.push(DraftPickLine::default());
                self.rows_changed = false;
            }
            "remove_create_line" => {
                if let Ok(idx) = text(payload, "value").parse::<usize>() {
                    if self.create_lines.len() > 1 && idx < self.create_lines.len() {
                        self.create_lines.remove(idx);
                    }
                }
                self.rows_changed = false;
            }
            "save_picking_list" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_CREATE);
                } else {
                    read_picking_draft_form(
                        payload,
                        "picking",
                        &mut self.create_form,
                        &mut self.create_lines,
                        Some(&mut self.create_company),
                    );
                    let Some(company_id) = self
                        .create_company
                        .filter(|id| self.companies.iter().any(|c| c.id == *id && !c.archived))
                    else {
                        self.flash.error("Select a company first.");
                        return Ok(());
                    };
                    let input = json!({
                        "company_id": company_id,
                        "warehouse_location_code": self.create_form.get("warehouse_location_code").cloned().unwrap_or_default(),
                        "sales_order_number": self.create_form.get("sales_order_number").cloned().unwrap_or_default(),
                        "customer_code": self.create_form.get("customer_code").cloned().unwrap_or_default(),
                        "reference": self.create_form.get("reference").cloned().unwrap_or_default(),
                        "notes": self.create_form.get("notes").cloned().unwrap_or_default(),
                        "lines": picking_lines_json(&self.create_lines),
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "save_picking_list",
                        crate::agent::PICKING_CREATE,
                        input,
                    )
                    .await?
                    {
                        Ok(wrote) => {
                            let id = wrote.number("id")?;
                            self.creating = false;
                            self.redirect =
                                Some((picking_address(id), "Picking list created.".into()));
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "create_from_sales_order" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_CREATE);
                } else {
                    let key = text(payload, "key");
                    match start_from_sales_order(
                        db,
                        &self.core,
                        scope,
                        credential,
                        key,
                        &self.sales_orders,
                    )
                    .await?
                    {
                        SalesOrderPickOutcome::Opened(pending) => {
                            self.flash = Flash::default();
                            self.pending_so_pick = Some(pending);
                            self.rows_changed = false;
                        }
                        SalesOrderPickOutcome::Created(to, msg) => self.redirect = Some((to, msg)),
                        SalesOrderPickOutcome::Error(msg) => self.flash.error(msg),
                    }
                }
            }
            "close_pick_so" => {
                self.flash = Flash::default();
                self.pending_so_pick = None;
                self.rows_changed = false;
            }
            "confirm_create_from_sales_order" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_CREATE);
                } else if let Some(pending) = &mut self.pending_so_pick {
                    match confirm_from_sales_order(
                        db,
                        &self.core,
                        scope,
                        credential,
                        pending,
                        self.can_configure,
                        payload,
                    )
                    .await?
                    {
                        SalesOrderPickOutcome::Created(to, msg) => {
                            self.pending_so_pick = None;
                            self.redirect = Some((to, msg));
                        }
                        SalesOrderPickOutcome::Error(msg) => {
                            self.flash.error(msg);
                            self.rows_changed = false;
                        }
                        SalesOrderPickOutcome::Opened(_) => {}
                    }
                }
            }
            "open_settings" => {
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.error(DENIED_CONFIG);
                } else {
                    self.configuring = true;
                    if self
                        .settings_company
                        .is_none_or(|id| !self.companies.iter().any(|c| c.id == id && !c.archived))
                    {
                        self.settings_company = self.default_writable_company();
                    }
                    if let Some(cid) = self.settings_company {
                        self.settings_location = self
                            .core
                            .warehouse
                            .get_default_picking_location(db, scope, cid)
                            .await?
                            .unwrap_or_default();
                    }
                }
            }
            "close_settings" => self.configuring = false,
            "settings_form" => {
                if let Ok(values) =
                    params::form_values_checked(payload, "settings", params::FIELD_LIMIT)
                {
                    if let Some(cid) = values
                        .get("company_id")
                        .and_then(|s| s.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                    {
                        self.settings_company = Some(cid);
                    }
                    if let Some(v) = values.get("default_picking_location_code") {
                        self.settings_location = v.clone();
                    }
                }
                self.rows_changed = false;
            }
            "save_picking_settings" => {
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.error(DENIED_CONFIG);
                } else {
                    if let Ok(values) =
                        params::form_values_checked(payload, "settings", params::FIELD_LIMIT)
                    {
                        if let Some(cid) = values
                            .get("company_id")
                            .and_then(|s| s.parse::<i64>().ok())
                            .filter(|id| *id > 0)
                        {
                            self.settings_company = Some(cid);
                        }
                        if let Some(v) = values.get("default_picking_location_code") {
                            self.settings_location = v.clone();
                        }
                    }
                    let Some(cid) = self
                        .settings_company
                        .filter(|id| self.companies.iter().any(|c| c.id == *id && !c.archived))
                    else {
                        self.flash.error("Select a company first.");
                        return Ok(());
                    };
                    let input = json!({
                        "company_id": cid,
                        "default_picking_location_code": self.settings_location,
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "save_picking_settings",
                        crate::agent::CONFIGURE_PICKING_LOC,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => {
                            self.configuring = false;
                            self.flash.success("Default picking location saved.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for PickingLists {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.list = parse_picking_lists_state(values)?;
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
                rows: if self.tab() == "orders" {
                    self.sales_orders.len()
                } else {
                    self.picking_lists.len()
                },
                ..LiveBody::default()
            })
        })
    }
}
