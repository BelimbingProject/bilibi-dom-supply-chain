//! Picking lists list page (`/supply-chain/picking-lists`), Confirmed sales orders tab,
//! New picking list modal and Default picking location modal.
use super::calls;
use super::lists::columns;
use super::order_form::company_select;
use super::picking_choices::{
    code_control, decode_custom_code, CodeControlSpec, PickingChoiceCatalog,
};
use super::picking_forms::{DraftPickLineRow, DraftPickingForm};
use super::picking_so_modal::{
    confirm_from_sales_order, start_from_sales_order, PendingSalesOrderPick, SalesOrderPickModal,
    SalesOrderPickOutcome,
};
use super::picking_view::{
    parse_picking_lists_state, render_picking_lists_header, render_picking_lists_table,
    render_picking_lists_tabs, render_sales_orders_table,
};
use super::shipment_view::Shipments;
use super::{
    allowed_companies, capabilities, company_choices, pick_company, picking_address, render, text,
    CompanyName, Core, Flash,
};
use crate::display_names::{CustomerNames, LocationNames};
use crate::order_lookup::OrderPage;
use crate::{PickingList, PickingStatus, CONFIGURE, PICKING_MANAGE, VIEW};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Choice, ColumnsOutcome, Field, FilterToolbar, FlashMap, Html, ListColumns, ListState,
    StatusKind, ToolbarControl,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

#[derive(Template)]
#[template(path = "picking_lists.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    create_company: Html,
    create_fields: Vec<Html>,
    create_notes: Field,
    create_lines: Vec<DraftPickLineRow>,
    configuring: bool,
    settings_company: Html,
    settings_location: Html,
    pick_so: SalesOrderPickModal,
    tabs: Html,
    toolbar: Html,
    table: Html,
    shipments: Html,
    shipment_warnings: Vec<&'static str>,
    shipment_jump: Html,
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
    orders: OrderPage,
    shipments: Shipments,
    customers: CustomerNames,
    locations: LocationNames,
    creating: bool,
    create_draft: DraftPickingForm,
    create_company: Option<i64>,
    configuring: bool,
    settings_company: Option<i64>,
    settings_location: String,
    settings_choices: PickingChoiceCatalog,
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
                        ("progress", "Picked / requested"),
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
                        ("lines", "Open lines"),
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
            orders: OrderPage::default(),
            shipments: Shipments::new(query)?,
            customers: CustomerNames::default(),
            locations: LocationNames::default(),
            creating: false,
            create_draft: DraftPickingForm::default(),
            create_company: None,
            configuring: false,
            settings_company: None,
            settings_location: String::new(),
            settings_choices: PickingChoiceCatalog::default(),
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

    fn keep_writable(&self, current: Option<i64>) -> Option<i64> {
        current
            .filter(|id| self.companies.iter().any(|c| c.id == *id && !c.archived))
            .or_else(|| self.default_writable_company())
    }

    fn read_settings_form(&mut self, payload: &Value) -> Result<()> {
        let values = params::form_values_checked(payload, "settings", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        if let Some(cid) = values
            .get("company_id")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0)
        {
            self.settings_company = Some(cid);
        }
        if let Some(v) = values.get("default_picking_location_code") {
            self.settings_location = decode_custom_code(v);
        }
        Ok(())
    }

    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let caps = capabilities(db, scope).await?;
        self.can_manage = caps.contains(PICKING_MANAGE);
        self.can_configure = caps.contains(CONFIGURE);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.grants(db, scope).await?;
        if self.rows_changed {
            self.companies = allowed_companies(&self.core.warehouse, db, scope, VIEW).await?;
            let allowed: Vec<i64> = self.companies.iter().map(|c| c.id).collect();
            let selected = pick_company(
                self.company_query.is_some(),
                self.company_query.as_deref().unwrap_or(""),
                scope.current_company().map(|c| c.get()),
                &allowed,
            );
            self.company_query = Some(selected.map(|id| id.to_string()).unwrap_or_default());
            let mut listed = match selected {
                Some(id) => vec![id],
                None => allowed,
            };
            let orders = self.tab() == "orders";
            let names: HashMap<_, _> = self.companies.iter().map(|c| (c.id, &c.name)).collect();
            listed.sort_by_key(|id| (names[id], *id));
            self.orders = self
                .core
                .warehouse
                .order_page(db, scope, &listed, orders.then_some(&self.list))
                .await?;
            if orders {
                self.picking_lists.clear();
                self.list.clamp_to_last_page(
                    self.orders.total.div_ceil(self.list.page_size.max(1)),
                    true,
                );
                self.shipments
                    .load(&self.core, db, scope, &listed, self.list.search.trim())
                    .await?;
                let customer_refs: Vec<_> = self
                    .orders
                    .rows
                    .iter()
                    .map(|o| {
                        (
                            o.customer_kind.as_deref(),
                            o.customer_id,
                            o.customer_code.as_deref(),
                        )
                    })
                    .collect();
                self.customers = self
                    .core
                    .resolve_customers(db, scope, &customer_refs)
                    .await?;
                self.order_columns
                    .load(&self.orders.rows, |o| o.id.to_string());
            } else {
                self.customers = CustomerNames::default();
                self.locations = self.core.resolve_locations(db, scope, &listed).await;
                let page = super::or_page(
                    self.core
                        .warehouse
                        .page_picking_lists(
                            db,
                            scope,
                            &listed,
                            PickingStatus::parse(self.status_filter()),
                            &self.locations.labels(),
                            &super::lists::browse(&self.list),
                        )
                        .await,
                )?;
                self.orders.lists_count = usize::try_from(page.total.max(0)).unwrap_or(0);
                self.picking_lists = page.rows;
                self.list_columns
                    .load(&self.picking_lists, |p| p.id.to_string());
            }
        }
        self.create_company = self.keep_writable(self.create_company);
        self.settings_company = self.keep_writable(self.settings_company);
        if let Some(cid) = self.creating.then_some(self.create_company).flatten() {
            self.create_draft
                .ensure_choices(&self.core, db, scope, cid)
                .await?;
        }
        if let Some(cid) = self.configuring.then_some(self.settings_company).flatten() {
            if self.settings_choices.company_id != cid {
                self.settings_choices =
                    PickingChoiceCatalog::load(&self.core, db, scope, cid).await?;
            }
        }
        Ok(())
    }

    pub(super) fn render(&mut self) -> Result<String> {
        let actions = render_picking_lists_header(self.can_configure, self.can_manage)?;
        let tabs = render_picking_lists_tabs(
            self.tab(),
            self.orders.lists_count,
            self.orders.total,
            self.company_query.as_deref().unwrap_or_default(),
        )?;

        let form = self.list.filters_form();
        let orders = self.tab() == "orders";
        let mut controls = vec![self.shipments.search_control(orders, &self.list.search)];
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
            if self.orders.total == 0 && (self.shipments.rows() > 0 || self.shipments.uncertain()) {
                Html::EMPTY
            } else {
                render_sales_orders_table(
                    &self.list,
                    &self.order_columns,
                    &self.orders,
                    &self.customers,
                    !needle.is_empty()
                        || (self.companies.len() > 1 && self.company_query.as_deref() != Some("")),
                    self.can_manage,
                    company_lookup,
                )?
            }
        } else {
            render_picking_lists_table(
                &mut self.list,
                &self.list_columns,
                &self.picking_lists,
                &self.locations,
                self.orders.lists_count as u64,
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
        let (create_fields, create_notes, create_lines) =
            self.create_draft
                .render("picking", "pick-create", "remove_create_line", true, None)?;
        let settings_company = company_select(
            "settings",
            "picking-settings-company-id",
            &writable,
            self.settings_company,
        )?;
        let settings_location = code_control(CodeControlSpec {
            id: "picking-settings-location",
            form: "settings",
            name: "default_picking_location_code",
            label: "Default picking location code",
            value: &self.settings_location,
            placeholder: "MAIN-WH",
            hint: "Leave blank to clear the default.",
            required: false,
            allow_custom: true,
            custom_label: "Use location",
            options: &self.settings_choices.locations,
            ..Default::default()
        })?;

        let pick_so = self
            .pending_so_pick
            .as_ref()
            .map(|pending| pending.build_view(self.can_configure))
            .transpose()?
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
            shipment_warnings: self.shipments.warnings(),
            shipment_jump: self.shipments.jump()?,
            shipments: if orders {
                self.shipments.render(&self.companies)?
            } else {
                Html::EMPTY
            },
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
            "clear-flash" => {
                self.rows_changed = false;
                self.flash.clear(payload.get("key").and_then(Value::as_str));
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
                if values.contains_key("search") || values.contains_key("company") {
                    self.shipments.reset_page();
                }
                self.list.apply_filters(&values);
            }
            "clear_orders" if self.tab() == "orders" => {
                self.list.search.clear();
                self.list.page = 1;
                self.company_query = Some(String::new());
                self.company_search.clear();
                self.shipments.reset_page();
            }
            "external_page" | "external_size" => {
                self.rows_changed = self.tab() == "orders";
                self.shipments.event(payload)?;
            }
            "shipment_grid" => {
                self.rows_changed = false;
                self.shipments.event(payload)?;
            }
            "sort" => {
                self.rows_changed = true;
                let _ = self.list.next_sort(text(payload, "sort"));
            }
            "page" => {
                self.rows_changed = true;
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
                    self.rows_changed = true;
                }
            }
            "open_picking" => {
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("create picking lists");
                } else {
                    self.creating = true;
                    if self
                        .create_company
                        .is_none_or(|id| !self.companies.iter().any(|c| c.id == id && !c.archived))
                    {
                        self.create_company = self.default_writable_company();
                    }
                    let default_loc = if let Some(cid) = self.create_company {
                        self.core
                            .warehouse
                            .get_default_picking_location(db, scope, cid)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        None
                    };
                    self.create_draft.reset_new(default_loc);
                }
            }
            "close_picking" => {
                self.rows_changed = false;
                self.creating = false;
            }
            "picking_form" => {
                self.create_draft
                    .read(payload, "picking", Some(&mut self.create_company), None)?;
                self.rows_changed = false;
            }
            "add_create_line" => {
                self.create_draft.add_line();
                self.rows_changed = false;
            }
            "remove_create_line" => {
                self.create_draft.remove_line(payload);
                self.rows_changed = false;
            }
            "save_picking_list" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("create picking lists");
                } else {
                    self.create_draft.read(
                        payload,
                        "picking",
                        Some(&mut self.create_company),
                        None,
                    )?;
                    let Some(company_id) = self
                        .create_company
                        .filter(|id| self.companies.iter().any(|c| c.id == *id && !c.archived))
                    else {
                        self.flash.error("Select a company first.");
                        return Ok(());
                    };
                    let input = json!({
                        "company_id": company_id,
                        "warehouse_location_code": self.create_draft.get("warehouse_location_code"),
                        "sales_order_number": self.create_draft.get("sales_order_number"),
                        "customer_code": self.create_draft.get("customer_code"),
                        "reference": self.create_draft.get("reference"),
                        "notes": self.create_draft.get("notes"),
                        "lines": self.create_draft.lines_json(),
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
                    self.flash.forbidden("create picking lists");
                } else {
                    let key = text(payload, "key");
                    match start_from_sales_order(
                        db,
                        &self.core,
                        scope,
                        credential,
                        key,
                        &self.orders.rows,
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
                    self.flash.forbidden("create picking lists");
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
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.forbidden("configure warehouse settings");
                } else {
                    self.configuring = true;
                    self.settings_choices = PickingChoiceCatalog::default();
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
            "close_settings" => {
                self.rows_changed = false;
                self.configuring = false;
            }
            "settings_form" => {
                self.read_settings_form(payload)?;
                self.rows_changed = false;
            }
            "save_picking_settings" => {
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.forbidden("configure warehouse settings");
                } else {
                    self.read_settings_form(payload)?;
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
                    self.company_query = values.get("company").cloned();
                    self.company_search.clear();
                    self.shipments = Shipments::new(values)?;
                    self.pending_so_pick = None;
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
                if !company.is_empty() || request.scope.current_company().is_some() {
                    query.insert("company".into(), company.clone());
                }
            }
            if self.tab() == "orders" {
                query.insert("tab".into(), "orders".into());
                if self.shipments.visible() {
                    query.extend(self.shipments.params());
                }
            }
            Ok(LiveBody {
                html,
                query,
                rows: if self.tab() == "orders" {
                    self.orders.rows.len() + self.shipments.rows()
                } else {
                    self.picking_lists.len()
                },
                ..LiveBody::default()
            })
        })
    }
}
