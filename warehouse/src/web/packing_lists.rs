//! Packing lists list page (`/supply-chain/packing-lists`).
use super::lists::{columns, sort};
use super::{
    allowed_companies, company_choices, or_empty, packing_address, packing_badge, pick_company,
    picking_address, render, text, CompanyName, Core, Flash,
};
use crate::display_names::LocationNames;
use crate::picking_contributions::{
    PACKING_LIST_RECORD_KIND, PICKING_LISTS_PATH, PICKING_LIST_RECORD_KIND,
};
use crate::{PackingList, PackingListQuery, PackingStatus, VIEW};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::{ParamNames, FILTERS_FORM},
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, Choice, Cluster, ColumnsOutcome, EmptyState, Filter, FilterToolbar, FlashMap,
    FlexRow, FlexTable, Html, ListColumns, ListSpec, ListState, Pagination, RecordLink, SortDir,
    TableEmpty, ToolbarControl,
};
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
            ("picking".into(), SortDir::Desc),
            ("warehouse".into(), SortDir::Asc),
            ("sales_order".into(), SortDir::Asc),
            ("packages".into(), SortDir::Desc),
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
                        ("picking", "Picking list"),
                        ("warehouse", "Warehouse"),
                        ("sales_order", "Sales order"),
                        ("packages", "Packages"),
                        ("status", "Status"),
                    ],
                    &["packages"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            framed,
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            packing_lists: Vec::new(),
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
        let status = PackingStatus::parse(self.status_filter());
        self.packing_lists = or_empty(
            self.core
                .warehouse
                .list_packing_lists_in(
                    db,
                    scope,
                    &listed,
                    PackingListQuery {
                        status,
                        picking_list_id: None,
                        limit: crate::MAX_LIMIT,
                    },
                )
                .await,
        )?;
        self.table_columns
            .load(&self.packing_lists, |p| p.id.to_string());
        self.locations = self.core.resolve_locations(db, scope, &listed).await;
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

        let needle = self.list.search.trim().to_lowercase();
        let locations = &self.locations;
        fn warehouse_label<'a>(locations: &'a LocationNames, pk: &'a PackingList) -> &'a str {
            locations.display(pk.company_id, &pk.warehouse_location_code)
        }
        let mut filtered: Vec<&PackingList> = self
            .packing_lists
            .iter()
            .filter(|pk| {
                needle.is_empty()
                    || format!("pkg-{}", pk.packing_number).contains(&needle)
                    || format!("pkl-{}", pk.picking_number).contains(&needle)
                    || warehouse_label(locations, pk)
                        .to_lowercase()
                        .contains(&needle)
                    || pk.warehouse_location_code.to_lowercase().contains(&needle)
                    || pk
                        .sales_order_number
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .collect();
        sort(&mut filtered, &self.list, |a, b, col| match col {
            "company" => self
                .company_name(a.company_id)
                .cmp(self.company_name(b.company_id)),
            "picking" => a.picking_number.cmp(&b.picking_number),
            "warehouse" => warehouse_label(locations, a).cmp(warehouse_label(locations, b)),
            "sales_order" => a.sales_order_number.cmp(&b.sales_order_number),
            "packages" => a.packages.len().cmp(&b.packages.len()),
            "status" => a.status.as_str().cmp(b.status.as_str()),
            _ => a.packing_number.cmp(&b.packing_number),
        });
        let page = self.list.paginate(&filtered);
        let rows = page
            .entries
            .iter()
            .map(|pk| {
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
                    .slot(
                        "picking",
                        render(&RecordLink {
                            workspace: self.framed,
                            kind: PICKING_LIST_RECORD_KIND,
                            record_id: &pk.picking_list_id.to_string(),
                            href: &picking_address(pk.picking_list_id),
                            class: "text-link hover:underline",
                            body: Html::text(&format!("PKL-{}", pk.picking_number)),
                        })?,
                    )
                    .slot("warehouse", Html::text(warehouse_label(locations, pk)))
                    .slot(
                        "sales_order",
                        Html::text(pk.sales_order_number.as_deref().unwrap_or("—")),
                    )
                    .slot("packages", Html::text(&pk.packages.len().to_string()))
                    .slot("status", packing_badge(pk.status)?))
            })
            .collect::<Result<Vec<_>>>()?;

        let mut table = FlexTable::new(
            "warehouse-packing-lists-table",
            self.table_columns.flex_columns(),
            rows,
        )
        .sorted(self.list.sort_by.as_deref(), self.list.sort_dir)
        .pagination(Pagination::new("packing-pager", page.counts, &PAGE_SIZES));
        table.event = "packing_grid";
        table.sort_event = "sort";
        table.zoom = self.table_columns.zoom;
        table.suggestions = self.table_columns.flex_suggestions();
        table.caption = "Packing lists";
        table.framed = false;
        table.actions = false;
        if page.entries.is_empty() {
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
                    "packing_grid" => {
                        self.rows_changed = false;
                        let values = params::string_values_checked(payload, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        if let ColumnsOutcome::Sort(c) = self.table_columns.handle(&values) {
                            self.list.next_sort(&c);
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
