//! Packing lists list page (`/supply-chain/packing-lists`).
use super::lists::{browse, columns};
use super::{
    allowed_companies, company_choices, or_page, packing_address, packing_badge, pick_company,
    picking_address, render, text, CompanyName, Core, Flash,
};
use crate::display_names::{CustomerNames, LocationNames};
use crate::picking_contributions::{
    PACKING_LIST_RECORD_KIND, PICKING_LISTS_PATH, PICKING_LIST_RECORD_KIND,
};
use crate::picking_records::quantity_unit;
use crate::{PackingList, PackingStatus, VIEW};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::{ParamNames, FILTERS_FORM},
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, Choice, Cluster, ColumnsOutcome, EmptyState, Filter, FilterToolbar, FlashMap,
    FlexRow, FlexTable, Html, ListColumns, ListSpec, ListState, PageCounts, Pagination, RecordLink,
    RecordState, RelatedRecord, SortDir, TableEmpty, ToolbarControl,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const PAGE_SIZES: [u64; 3] = [25, 50, 100];

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("customer".into(), SortDir::Asc),
            ("sales_order".into(), SortDir::Asc),
            ("reference".into(), SortDir::Asc),
            ("ship_to".into(), SortDir::Asc),
            ("quantity".into(), SortDir::Desc),
            ("packages".into(), SortDir::Desc),
            ("picking".into(), SortDir::Desc),
            ("warehouse".into(), SortDir::Asc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("number".into()),
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 25,
        page_size_param: "per_page".into(),
        filters: BTreeMap::from([(
            "status".into(),
            Filter::one_of(&["all", "draft", "packed", "cancelled"], "all"),
        )]),
        omit_blank: vec!["search".into()],
        omit_defaults: true,
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        ..ListSpec::default()
    }
    .shared()
    .expect("packing lists spec")
});

fn parse(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)
}

#[derive(Template)]
#[template(path = "packing_lists.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    toolbar: Html,
    table: Html,
}

#[derive(Template)]
#[template(path = "packing_order_cell.html")]
struct PackingOrderCell<'a> {
    order: Option<&'a str>,
    reference: Option<&'a str>,
}

#[derive(Template)]
#[template(path = "packing_qty_cell.html")]
struct PackingQtyCell {
    qty: String,
    packages: usize,
}

pub(super) struct PackingLists {
    core: Arc<Core>,
    list: ListState,
    table_columns: ListColumns,
    rows_changed: bool,
    framed: bool,
    companies: Vec<CompanyName>,
    company_query: Option<String>,
    company_search: String,
    packing_lists: Vec<PackingList>,
    total: i64,
    customers: CustomerNames,
    locations: LocationNames,
    flash: Flash,
}

impl PackingLists {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        Ok(Self {
            core,
            list: parse(query)?,
            table_columns: ListColumns::mount(
                "warehouse-packing-lists-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Number"),
                        ("customer", "Customer"),
                        ("sales_order", "Sales order"),
                        ("reference", "Reference"),
                        ("ship_to", "Destination"),
                        ("quantity", "Quantity"),
                        ("packages", "Packages"),
                        ("picking", "Picking list"),
                        ("warehouse", "Warehouse"),
                        ("status", "Status"),
                    ],
                    &["quantity", "packages"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            framed,
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            packing_lists: Vec::new(),
            total: 0,
            customers: CustomerNames::default(),
            locations: LocationNames::default(),
            flash: Flash::default(),
        })
    }

    fn status_filter(&self) -> &str {
        self.list
            .filters
            .get("status")
            .map_or("all", String::as_str)
    }

    fn company_name(&self, id: i64) -> &str {
        self.companies
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.as_str())
            .unwrap_or("")
    }

    pub(super) async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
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
        self.locations = self.core.resolve_locations(db, scope, &listed).await;
        let page = or_page(
            self.core
                .warehouse
                .page_packing_lists(
                    db,
                    scope,
                    &listed,
                    PackingStatus::parse(self.status_filter()),
                    &self.locations.labels(),
                    &browse(&self.list),
                )
                .await,
        )?;
        self.total = page.total;
        self.packing_lists = page.rows;
        let customer_refs: Vec<_> = self
            .packing_lists
            .iter()
            .map(|pk| {
                (
                    pk.customer_kind.as_deref(),
                    pk.customer_id,
                    pk.customer_code.as_deref(),
                )
            })
            .collect();
        self.customers = self
            .core
            .resolve_customers(db, scope, &customer_refs)
            .await?;
        self.table_columns
            .load(&self.packing_lists, |p| p.id.to_string());
        Ok(())
    }

    pub(super) fn render(&mut self) -> Result<String> {
        let actions = render(&Cluster {
            parts: vec![render(&Button {
                id: "go-picking-lists",
                href: PICKING_LISTS_PATH,
                body: Html::text("Picking lists"),
                ..Button::default()
            })?],
        })?;

        let form = self.list.filters_form();
        let mut controls = vec![
            ToolbarControl::search(
                "packing-search",
                "search",
                "Search packing lists",
                form.get("search").map_or("", String::as_str),
                "Search packing lists…",
            ),
            ToolbarControl::select(
                "packing-status-filter",
                "status",
                "Status",
                form.get("status").map_or("all", String::as_str),
                vec![
                    Choice::new("All statuses", "all"),
                    Choice::new("Draft", "draft"),
                    Choice::new("Packed", "packed"),
                    Choice::new("Cancelled", "cancelled"),
                ],
            ),
        ];
        if self.companies.len() > 1 {
            let selected = self.company_query.as_deref().unwrap_or("");
            let picked = self
                .companies
                .iter()
                .find(|c| c.id.to_string() == selected)
                .map(|c| Choice::new(&c.name, selected))
                .unwrap_or_else(|| Choice::new("All companies", ""));
            controls.push(ToolbarControl::combobox(
                "packing-company-filter",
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
        let toolbar = render(&FilterToolbar::new("packing-filters", controls))?;

        let locations = &self.locations;
        let customers = &self.customers;
        fn warehouse_label<'a>(locations: &'a LocationNames, pk: &'a PackingList) -> &'a str {
            locations.display(pk.company_id, &pk.warehouse_location_code)
        }
        fn one_line_destination(raw: Option<&str>) -> String {
            let Some(text) = raw else {
                return "—".into();
            };
            let joined = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            if joined.is_empty() {
                "—".into()
            } else {
                joined
            }
        }
        fn packed_quantity_summary(pk: &PackingList) -> String {
            let mut by_unit = BTreeMap::<&str, Decimal>::new();
            for line in pk.packages.iter().flat_map(|p| &p.lines) {
                *by_unit.entry(line.unit.as_str()).or_default() += line.quantity;
            }
            if by_unit.is_empty() {
                return "—".into();
            }
            by_unit
                .into_iter()
                .map(|(unit, qty)| quantity_unit(qty, unit))
                .collect::<Vec<_>>()
                .join(" · ")
        }
        let total = u64::try_from(self.total.max(0)).unwrap_or(0);
        self.list
            .clamp_to_last_page(total.div_ceil(self.list.page_size.max(1)), true);
        let counts = PageCounts::new(self.list.page, self.list.page_size, total);
        let rows = self
            .packing_lists
            .iter()
            .map(|pk| {
                let customer = customers
                    .display(
                        pk.customer_kind.as_deref(),
                        pk.customer_id,
                        pk.customer_code.as_deref(),
                    )
                    .unwrap_or("—");
                let order_cell = render(&PackingOrderCell {
                    order: pk
                        .sales_order_number
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    reference: pk
                        .reference
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                })?;
                let qty_cell = render(&PackingQtyCell {
                    qty: packed_quantity_summary(pk),
                    packages: pk.packages.len(),
                })?;
                Ok(FlexRow::new(pk.id.to_string())
                    .slot("company", Html::text(self.company_name(pk.company_id)))
                    .slot(
                        "number",
                        render(&RecordLink {
                            workspace: self.framed,
                            kind: PACKING_LIST_RECORD_KIND,
                            record_id: &pk.id.to_string(),
                            href: &packing_address(pk.id),
                            class: "text-link hover:underline",
                            body: Html::text(&format!("PKG-{}", pk.packing_number)),
                        })?,
                    )
                    .slot("customer", Html::text(customer))
                    .slot("sales_order", order_cell)
                    .slot(
                        "reference",
                        Html::text(
                            pk.reference
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("—"),
                        ),
                    )
                    .slot(
                        "ship_to",
                        Html::text(&one_line_destination(pk.ship_to.as_deref())),
                    )
                    .slot("quantity", qty_cell)
                    .slot("packages", Html::text(&pk.packages.len().to_string()))
                    .slot(
                        "picking",
                        render(
                            &RelatedRecord::new(
                                format!("packing-{}-picking", pk.id),
                                PICKING_LIST_RECORD_KIND,
                                pk.picking_list_id.to_string(),
                                RecordState::Named {
                                    label: format!("PKL-{}", pk.picking_number),
                                    href: Some(picking_address(pk.picking_list_id)),
                                },
                            )
                            .workspace(self.framed),
                        )?,
                    )
                    .slot("warehouse", Html::text(warehouse_label(locations, pk)))
                    .slot("status", packing_badge(pk.status)?))
            })
            .collect::<Result<Vec<_>>>()?;

        let mut table = FlexTable::new(
            "warehouse-packing-lists-table",
            self.table_columns.flex_columns(),
            rows,
        )
        .phone_columns(&[
            "number",
            "status",
            "customer",
            "sales_order",
            "ship_to",
            "quantity",
        ])
        .sorted(self.list.sort_by.as_deref(), self.list.sort_dir)
        .pagination(Pagination::new("packing-pager", counts, &PAGE_SIZES));
        table.event = "packing_grid";
        table.sort_event = "sort";
        table.zoom = self.table_columns.zoom;
        table.suggestions = self.table_columns.flex_suggestions();
        table.caption = "Packing lists";
        table.framed = false;
        table.actions = false;
        if self.packing_lists.is_empty() {
            table.empty = Some(TableEmpty::State(EmptyState::missing(
                "No packing lists yet",
                "Open a picked picking list and choose Create packing list to pack goods into packages.",
            )));
        }

        View {
            flash: self.flash.map(),
            actions,
            toolbar,
            table: render(&table)?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for PackingLists {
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
                LiveInput::Event(payload) => match text(payload, "type") {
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
                        self.list.apply_filters(&values);
                    }
                    "sort" => {
                        let _ = self.list.next_sort(text(payload, "sort"));
                    }
                    "page" => {
                        self.list
                            .put_page(payload.get("page").and_then(Value::as_str));
                    }
                    "packing_grid" => {
                        self.rows_changed = false;
                        let values = params::string_values_checked(payload, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        if let ColumnsOutcome::Sort(c) = self.table_columns.handle(&values) {
                            self.list.next_sort(&c);
                            self.rows_changed = true;
                        }
                    }
                    _ => {}
                },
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
                rows: self.packing_lists.len(),
                ..LiveBody::default()
            })
        })
    }
}
