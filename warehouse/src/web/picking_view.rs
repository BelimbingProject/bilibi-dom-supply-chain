//! Table renderers for Picking lists (`/supply-chain/picking-lists`) and
//! Picking list detail (`/supply-chain/picking-lists/{id}`).
use super::lists::{sort, Grid, TwoLineCell};
use super::{label, packing_address, packing_badge, picking_address, picking_badge, render};
use crate::display_names::{CustomerNames, LocationNames};
use crate::picking_contributions::{
    PACKING_LIST_RECORD_KIND, PICKING_LISTS_PATH, PICKING_LIST_RECORD_KIND,
};
use crate::{
    PackingEvent, PackingList, PackingPackage, PackingPackageLine, PickingAllocation, PickingEvent,
    PickingList, PickingListLine,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision, Rendered};
use bilibi_ui::{
    list_state::ParamNames, Button, ButtonVariant, Cluster, EmptyState, Filter, FlexRow, FlexTable,
    Html, ListColumns, ListSpec, ListState, Pagination, RecordLink, RowMode, SortDir, Tab,
    TableEmpty, Tabs,
};
use rust_decimal::Decimal;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
    time::SystemTime,
};

const PAGE_SIZES: [u64; 3] = [25, 50, 100];

static PICKING_LISTS_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("warehouse".into(), SortDir::Asc),
            ("sales_order".into(), SortDir::Asc),
            ("lines".into(), SortDir::Desc),
            ("progress".into(), SortDir::Desc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("number".into()),
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 25,
        page_size_param: "per_page".into(),
        filters: BTreeMap::from([
            ("tab".into(), Filter::one_of(&["lists"], "lists")),
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "all",
                        "draft",
                        "in_progress",
                        "picked",
                        "packed",
                        "cancelled",
                    ],
                    "all",
                ),
            ),
        ]),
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
    .expect("picking lists spec")
});

pub(super) fn parse_picking_lists_state(query: &HashMap<String, String>) -> Result<ListState> {
    static ORDERS: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
        ListSpec {
            sortable: BTreeMap::from([
                ("company".into(), SortDir::Asc),
                ("order".into(), SortDir::Desc),
                ("customer".into(), SortDir::Asc),
                ("lines".into(), SortDir::Desc),
                ("open_qty".into(), SortDir::Desc),
            ]),
            default_sort: Some("order".into()),
            filters: BTreeMap::from([("tab".into(), Filter::one_of(&["orders"], "orders"))]),
            ..(**PICKING_LISTS_SPEC).clone()
        }
        .shared()
        .expect("confirmed sales orders spec")
    });
    let spec = if query.get("tab").is_some_and(|tab| tab == "orders") {
        ORDERS.clone()
    } else {
        PICKING_LISTS_SPEC.clone()
    };
    ListState::parse(query, spec).map_err(|_| Error::Internal)
}

pub(super) fn render_picking_lists_header(can_configure: bool, can_manage: bool) -> Result<Html> {
    let mut header_buttons = Vec::new();
    if can_configure {
        header_buttons.push(render(&Button {
            id: "open-picking-settings",
            button_type: "button",
            event: "open_settings",
            body: Html::text("Default picking location"),
            ..Button::default()
        })?);
    }
    if can_manage {
        header_buttons.push(render(&Button {
            id: "new-picking-list",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "open_picking",
            body: Html::text("New picking list"),
            ..Button::default()
        })?);
    }
    render(&Cluster {
        parts: header_buttons,
    })
}

pub(super) fn render_picking_lists_tabs(
    current: &str,
    lists_count: usize,
    orders_count: u64,
    company: &str,
) -> Result<Html> {
    let address = |tab: &str| {
        bilibi_ui::params::address(
            PICKING_LISTS_PATH,
            &HashMap::from([
                ("company".into(), company.into()),
                ("tab".into(), tab.into()),
            ]),
        )
    };
    let lists_addr = address("lists");
    let orders_addr = address("orders");
    render(&Tabs {
        id: "picking-lists-tabs",
        label: "Picking views",
        class: "mt-5",
        tabs: vec![
            Tab {
                id: "picking-tab-lists",
                count: lists_count.to_string(),
                ..Tab::patch(&lists_addr, "All lists", current == "lists")
            },
            Tab {
                id: "picking-tab-orders",
                count: orders_count.to_string(),
                ..Tab::patch(&orders_addr, "Confirmed sales orders", current == "orders")
            },
        ],
    })
}

#[derive(Template)]
#[template(path = "instant.html")]
struct Instant {
    id: String,
    value: Rendered,
}

pub(super) fn instant(
    display: &DisplayContext,
    id: impl Into<String>,
    at: SystemTime,
) -> Result<Html> {
    let ts = jiff::Timestamp::try_from(at).map_err(|_| Error::Internal)?;
    render(&Instant {
        id: id.into(),
        value: display.render(ts, Format::DateTime, Precision::Second),
    })
}

pub(super) fn render_sales_orders_table(
    list: &ListState,
    columns: &ListColumns,
    page: &crate::order_lookup::OrderPage,
    customers: &CustomerNames,
    filtered: bool,
    can_manage: bool,
    company_name: impl Fn(i64) -> String,
) -> Result<Html> {
    fn order_customer_label<'a>(
        customers: &'a CustomerNames,
        o: &'a crate::order_lookup::OpenOrder,
    ) -> &'a str {
        customers
            .display(
                o.customer_kind.as_deref(),
                o.customer_id,
                o.customer_code.as_deref(),
            )
            .unwrap_or("—")
    }
    let counts = bilibi_ui::PageCounts::new(list.page, list.page_size, page.total);
    let rows = page
        .rows
        .iter()
        .map(|o| {
            let mut row = FlexRow::new(o.id.to_string())
                .slot("company", Html::text(&company_name(o.company_id)))
                .slot("order", Html::text(&o.sales_order_number))
                .slot("customer", Html::text(order_customer_label(customers, o)))
                .slot("lines", Html::text(&o.lines.to_string()))
                .slot("open_qty", Html::text(&super::format_qty(o.open_qty)));
            if can_manage {
                row.actions = render(&Button {
                    id: &format!("pick-so-{}", o.sales_order_id),
                    button_type: "button",
                    variant: ButtonVariant::Primary,
                    event: "create_from_sales_order",
                    data_key: &format!("{}:{}", o.company_id, o.sales_order_id),
                    body: Html::text("Create picking list"),
                    ..Button::default()
                })?;
            }
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut table = FlexTable::new(
        "warehouse-confirmed-sales-orders-table",
        columns.flex_columns(),
        rows,
    )
    .phone_columns(&["order", "customer", "open_qty", "company"])
    .sorted(list.sort_by.as_deref(), list.sort_dir)
    .pagination(Pagination::new("picking-pager", counts, &PAGE_SIZES));
    table.event = "picking_grid";
    table.sort_event = "sort";
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.caption = "Confirmed sales orders";
    table.framed = false;
    table.actions = can_manage;
    if page.rows.is_empty() {
        let empty = if filtered {
            EmptyState::missing("No matching orders", "").action(render(&Button {
                id: "clear-order-filters",
                button_type: "button",
                event: "clear_orders",
                body: Html::text("Clear filters"),
                ..Default::default()
            })?)
        } else {
            EmptyState::missing(
                "No open confirmed sales orders",
                "Check All lists for orders already assigned to a picking list.",
            )
        };
        table.empty = Some(TableEmpty::State(empty));
    }
    render(&table)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_picking_lists_table(
    list: &mut ListState,
    columns: &ListColumns,
    lists: &[PickingList],
    locations: &LocationNames,
    customers: &CustomerNames,
    needle: &str,
    framed: bool,
    company_name: impl Fn(i64) -> String,
) -> Result<Html> {
    fn warehouse_label<'a>(locations: &'a LocationNames, p: &'a PickingList) -> &'a str {
        locations.display(p.company_id, &p.warehouse_location_code)
    }
    fn list_customer_label<'a>(customers: &'a CustomerNames, p: &'a PickingList) -> &'a str {
        customers
            .display(
                p.customer_kind.as_deref(),
                p.customer_id,
                p.customer_code.as_deref(),
            )
            .unwrap_or("")
    }
    let mut filtered: Vec<&PickingList> = lists
        .iter()
        .filter(|p| {
            needle.is_empty()
                || format!("pkl-{}", p.picking_number).contains(needle)
                || warehouse_label(locations, p)
                    .to_lowercase()
                    .contains(needle)
                || p.warehouse_location_code.to_lowercase().contains(needle)
                || p.sales_order_number
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
                || list_customer_label(customers, p)
                    .to_lowercase()
                    .contains(needle)
                || p.customer_code
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
        })
        .collect();
    sort(&mut filtered, list, |a, b, col| match col {
        "company" => company_name(a.company_id).cmp(&company_name(b.company_id)),
        "warehouse" => warehouse_label(locations, a).cmp(warehouse_label(locations, b)),
        "sales_order" => a.sales_order_number.cmp(&b.sales_order_number),
        "lines" => a.lines.len().cmp(&b.lines.len()),
        "progress" => {
            let pa: Decimal = a.lines.iter().map(|l| l.picked_quantity).sum();
            let pb: Decimal = b.lines.iter().map(|l| l.picked_quantity).sum();
            pa.cmp(&pb)
        }
        "status" => a.status.as_str().cmp(b.status.as_str()),
        _ => a.picking_number.cmp(&b.picking_number),
    });
    let page = list.paginate(&filtered);
    let rows = page
        .entries
        .iter()
        .map(|p| {
            let req: Decimal = p.lines.iter().map(|l| l.requested_quantity).sum();
            let picked: Decimal = p.lines.iter().map(|l| l.picked_quantity).sum();
            Ok(FlexRow::new(p.id.to_string())
                .slot("company", Html::text(&company_name(p.company_id)))
                .slot(
                    "number",
                    render(&RecordLink {
                        workspace: framed,
                        kind: PICKING_LIST_RECORD_KIND,
                        record_id: &p.id.to_string(),
                        href: &picking_address(p.id),
                        class: "text-link hover:underline",
                        body: Html::text(&format!("PKL-{}", p.picking_number)),
                    })?,
                )
                .slot("warehouse", Html::text(warehouse_label(locations, p)))
                .slot(
                    "sales_order",
                    Html::text(p.sales_order_number.as_deref().unwrap_or("—")),
                )
                .slot("lines", Html::text(&p.lines.len().to_string()))
                .slot(
                    "progress",
                    Html::text(&format!(
                        "{} / {}",
                        super::format_qty(picked),
                        super::format_qty(req)
                    )),
                )
                .slot("status", picking_badge(p.status)?))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut table = FlexTable::new(
        "warehouse-picking-lists-table",
        columns.flex_columns(),
        rows,
    )
    .sorted(list.sort_by.as_deref(), list.sort_dir)
    .pagination(Pagination::new("picking-pager", page.counts, &PAGE_SIZES));
    table.event = "picking_grid";
    table.sort_event = "sort";
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.caption = "Picking lists";
    table.framed = false;
    table.actions = false;
    if page.entries.is_empty() {
        table.empty = Some(TableEmpty::State(EmptyState::missing(
            "No picking lists yet",
            "Create a picking list from a confirmed sales order or enter lines manually.",
        )));
    }
    render(&table)
}

pub(super) fn render_detail_tables(
    display: &DisplayContext,
    list: &PickingList,
    packings: &[PackingList],
    lines_grid: &Grid,
    allocs_grid: &Grid,
    packings_grid: &Grid,
    history_grid: &Grid,
) -> Result<(Html, Html, Html, Html)> {
    let compact_lines = lines_grid.columns.mode() == RowMode::Compact;
    fn item_sort(l: &PickingListLine) -> &str {
        l.description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(&l.item_ref)
    }
    let mut lines: Vec<&PickingListLine> = list.lines.iter().collect();
    sort(&mut lines, &lines_grid.list, |a, b, col| match col {
        "bin" => a.bin_code.cmp(&b.bin_code),
        "item" => item_sort(a)
            .cmp(item_sort(b))
            .then(a.item_ref.cmp(&b.item_ref)),
        "unit" => a.unit.cmp(&b.unit),
        "requested" => a.requested_quantity.cmp(&b.requested_quantity),
        "picked" => a.picked_quantity.cmp(&b.picked_quantity),
        "short" => a.short_quantity.cmp(&b.short_quantity),
        "remaining" => a.remaining_quantity().cmp(&b.remaining_quantity()),
        "short_reason" => a.short_reason.cmp(&b.short_reason),
        _ => a
            .pick_sequence
            .cmp(&b.pick_sequence)
            .then(a.line_number.cmp(&b.line_number)),
    });
    let line_rows: Vec<FlexRow> = lines
        .into_iter()
        .map(|l| {
            let item = match l
                .description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                Some(desc) => render(&TwoLineCell {
                    first: Html::text(desc),
                    second: (!compact_lines).then_some(l.item_ref.as_str()),
                })?,
                None => Html::text(&l.item_ref),
            };
            Ok(FlexRow::new(l.id.to_string())
                .slot("seq", Html::text(&l.pick_sequence.to_string()))
                .slot("bin", Html::text(l.bin_code.as_deref().unwrap_or("—")))
                .slot("item", item)
                .slot("unit", Html::text(&l.unit))
                .slot(
                    "requested",
                    Html::text(&super::format_qty(l.requested_quantity)),
                )
                .slot("picked", Html::text(&super::format_qty(l.picked_quantity)))
                .slot("short", Html::text(&super::format_qty(l.short_quantity)))
                .slot(
                    "remaining",
                    Html::text(&super::format_qty(l.remaining_quantity())),
                )
                .slot(
                    "short_reason",
                    Html::text(l.short_reason.as_deref().unwrap_or("—")),
                ))
        })
        .collect::<Result<Vec<_>>>()?;
    let lines_table = lines_grid.table_phone_table(
        "Pick lines",
        line_rows,
        EmptyState::missing("No lines", "This picking list has no lines."),
        &["item", "requested", "remaining"],
    )?;

    let mut allocs: Vec<&PickingAllocation> = list.allocations.iter().collect();
    sort(&mut allocs, &allocs_grid.list, |a, b, col| match col {
        "item" => a.item_ref.cmp(&b.item_ref),
        "lot" => a.lot_code.cmp(&b.lot_code),
        "picked" => a.picked_quantity.cmp(&b.picked_quantity),
        "packed" => a.packed_quantity.cmp(&b.packed_quantity),
        "unpacked" => a.unpacked_quantity().cmp(&b.unpacked_quantity()),
        _ => a
            .pick_number
            .cmp(&b.pick_number)
            .then(a.line_number.cmp(&b.line_number)),
    });
    let alloc_rows: Vec<FlexRow> = allocs
        .into_iter()
        .map(|a| {
            FlexRow::new(a.id.to_string())
                .slot("pick", Html::text(&format!("#{}", a.pick_number)))
                .slot("item", Html::text(&format!("{} ({})", a.item_ref, a.unit)))
                .slot("lot", Html::text(a.lot_code.as_deref().unwrap_or("—")))
                .slot("picked", Html::text(&super::format_qty(a.picked_quantity)))
                .slot("packed", Html::text(&super::format_qty(a.packed_quantity)))
                .slot(
                    "unpacked",
                    Html::text(&super::format_qty(a.unpacked_quantity())),
                )
        })
        .collect();
    let allocations_table = allocs_grid.table_phone(
        "Confirmed lot picks",
        alloc_rows,
        EmptyState::missing(
            "No confirmed picks yet",
            "Use Confirm pick to record picked quantities and lots.",
        ),
        &["item", "lot", "picked", "packed", "unpacked"],
    )?;

    let mut sorted_packings: Vec<&PackingList> = packings.iter().collect();
    sort(
        &mut sorted_packings,
        &packings_grid.list,
        |a, b, col| match col {
            "packages" => a.packages.len().cmp(&b.packages.len()),
            "status" => a.status.as_str().cmp(b.status.as_str()),
            _ => a.packing_number.cmp(&b.packing_number),
        },
    );
    let pkg_rows = sorted_packings
        .into_iter()
        .map(|pk| {
            Ok(FlexRow::new(pk.id.to_string())
                .slot(
                    "number",
                    render(&RecordLink {
                        workspace: false,
                        kind: PACKING_LIST_RECORD_KIND,
                        record_id: &pk.id.to_string(),
                        href: &packing_address(pk.id),
                        class: "text-link hover:underline",
                        body: Html::text(&format!("PKG-{}", pk.packing_number)),
                    })?,
                )
                .slot("packages", Html::text(&pk.packages.len().to_string()))
                .slot("status", packing_badge(pk.status)?))
        })
        .collect::<Result<Vec<_>>>()?;
    let packings_table = packings_grid.table(
        "Packing lists",
        pkg_rows,
        EmptyState::missing(
            "No packing lists yet",
            "Create a packing list once items have been picked.",
        ),
    )?;

    let mut events: Vec<&PickingEvent> = list.events.iter().collect();
    sort(&mut events, &history_grid.list, |a, b, col| match col {
        "move" => a.to_status.as_str().cmp(b.to_status.as_str()),
        "reason" => a.reason.cmp(&b.reason),
        _ => a.occurred_at.cmp(&b.occurred_at).then(a.id.cmp(&b.id)),
    });
    let hist_rows = events
        .into_iter()
        .map(|e| {
            let transition = match e.from_status {
                Some(from) => {
                    format!("{} → {}", label(from.as_str()), label(e.to_status.as_str()))
                }
                None => label(e.to_status.as_str()),
            };
            Ok(FlexRow::new(e.id.to_string())
                .slot(
                    "when",
                    instant(display, format!("picking-event-{}", e.id), e.occurred_at)?,
                )
                .slot("move", Html::text(&transition))
                .slot("reason", Html::text(e.reason.as_deref().unwrap_or("—"))))
        })
        .collect::<Result<Vec<_>>>()?;
    let history_table = history_grid.table(
        "History",
        hist_rows,
        EmptyState::missing("No history", "Status changes appear here."),
    )?;

    Ok((
        lines_table,
        allocations_table,
        packings_table,
        history_table,
    ))
}

fn format_weights(pkg: &PackingPackage) -> String {
    let Some(unit) = pkg.weight_unit.as_deref() else {
        return "—".into();
    };
    match (pkg.gross_weight, pkg.net_weight) {
        (Some(g), Some(n)) => format!("{g} / {n} {unit}"),
        (Some(g), None) => format!("{g} gross {unit}"),
        (None, Some(n)) => format!("{n} net {unit}"),
        (None, None) => "—".into(),
    }
}

fn format_dimensions(pkg: &PackingPackage) -> String {
    let Some(unit) = pkg.dimension_unit.as_deref() else {
        return "—".into();
    };
    let parts: Vec<String> = [pkg.length, pkg.width, pkg.height]
        .into_iter()
        .flatten()
        .map(|d| d.to_string())
        .collect();
    if parts.is_empty() {
        "—".into()
    } else {
        format!("{} {unit}", parts.join(" × "))
    }
}

pub(super) fn render_packing_tables(
    display: &DisplayContext,
    packing: &PackingList,
    packages_grid: &Grid,
    items_grid: &Grid,
    history_grid: &Grid,
) -> Result<(Html, Html, Html)> {
    let mut pkgs: Vec<&PackingPackage> = packing.packages.iter().collect();
    sort(&mut pkgs, &packages_grid.list, |a, b, col| match col {
        "type" => a.package_type.cmp(&b.package_type),
        "weights" => a
            .gross_weight
            .cmp(&b.gross_weight)
            .then(a.net_weight.cmp(&b.net_weight)),
        "dimensions" => a
            .length
            .cmp(&b.length)
            .then(a.width.cmp(&b.width))
            .then(a.height.cmp(&b.height)),
        "items" => a.lines.len().cmp(&b.lines.len()),
        "notes" => a.notes.cmp(&b.notes),
        _ => a.package_number.cmp(&b.package_number),
    });
    let pkg_rows: Vec<FlexRow> = pkgs
        .into_iter()
        .map(|p| {
            FlexRow::new(p.id.to_string())
                .slot("number", Html::text(&p.package_number.to_string()))
                .slot("type", Html::text(&p.package_type))
                .slot("weights", Html::text(&format_weights(p)))
                .slot("dimensions", Html::text(&format_dimensions(p)))
                .slot("items", Html::text(&p.lines.len().to_string()))
                .slot("notes", Html::text(p.notes.as_deref().unwrap_or("—")))
        })
        .collect();
    let packages_table = packages_grid.table(
        "Packages",
        pkg_rows,
        EmptyState::missing("No packages", "This packing list has no packages."),
    )?;

    let mut items: Vec<(&PackingPackage, &PackingPackageLine)> = packing
        .packages
        .iter()
        .flat_map(|pkg| pkg.lines.iter().map(move |line| (pkg, line)))
        .collect();
    sort(&mut items, &items_grid.list, |a, b, col| match col {
        "item" => a.1.item_ref.cmp(&b.1.item_ref),
        "lot" => a.1.lot_code.cmp(&b.1.lot_code),
        "qty" => a.1.quantity.cmp(&b.1.quantity),
        "unit" => a.1.unit.cmp(&b.1.unit),
        _ => {
            a.0.package_number
                .cmp(&b.0.package_number)
                .then(a.1.line_number.cmp(&b.1.line_number))
        }
    });
    let item_rows: Vec<FlexRow> = items
        .into_iter()
        .map(|(pkg, line)| {
            let item = match line.description.as_deref() {
                Some(d) if !d.is_empty() => format!("{} — {d}", line.item_ref),
                _ => line.item_ref.clone(),
            };
            FlexRow::new(line.id.to_string())
                .slot("pkg", Html::text(&pkg.package_number.to_string()))
                .slot("item", Html::text(&item))
                .slot("lot", Html::text(line.lot_code.as_deref().unwrap_or("—")))
                .slot("qty", Html::text(&super::format_qty(line.quantity)))
                .slot("unit", Html::text(&line.unit))
        })
        .collect();
    let items_table = items_grid.table_phone(
        "Packed items",
        item_rows,
        EmptyState::missing("No packed items", "Packed lot items appear here."),
        &["item", "lot", "qty", "unit", "pkg"],
    )?;

    let mut events: Vec<&PackingEvent> = packing.events.iter().collect();
    sort(&mut events, &history_grid.list, |a, b, col| match col {
        "move" => a.to_status.as_str().cmp(b.to_status.as_str()),
        "reason" => a.reason.cmp(&b.reason),
        _ => a.occurred_at.cmp(&b.occurred_at).then(a.id.cmp(&b.id)),
    });
    let hist_rows = events
        .into_iter()
        .map(|e| {
            let transition = match e.from_status {
                Some(from) => {
                    format!("{} → {}", label(from.as_str()), label(e.to_status.as_str()))
                }
                None => label(e.to_status.as_str()),
            };
            Ok(FlexRow::new(e.id.to_string())
                .slot(
                    "when",
                    instant(display, format!("packing-event-{}", e.id), e.occurred_at)?,
                )
                .slot("move", Html::text(&transition))
                .slot("reason", Html::text(e.reason.as_deref().unwrap_or("—"))))
        })
        .collect::<Result<Vec<_>>>()?;
    let history_table = history_grid.table(
        "History",
        hist_rows,
        EmptyState::missing("No history", "Status changes appear here."),
    )?;

    Ok((packages_table, items_table, history_table))
}

pub(super) fn render_picking_facts(
    list: &PickingList,
    locations: &LocationNames,
    customers: &CustomerNames,
) -> Result<Html> {
    let warehouse_name = locations.display(list.company_id, &list.warehouse_location_code);
    let customer_name = customers
        .display(
            list.customer_kind.as_deref(),
            list.customer_id,
            list.customer_code.as_deref(),
        )
        .unwrap_or("—");
    let mut fact_items = vec![
        bilibi_ui::Fact {
            title: "Warehouse location",
            id: "fact-warehouse",
            value: Html::text(warehouse_name),
        },
        bilibi_ui::Fact {
            title: "Sales order",
            id: "fact-sales-order",
            value: Html::text(list.sales_order_number.as_deref().unwrap_or("—")),
        },
        bilibi_ui::Fact {
            title: "Customer",
            id: "fact-customer",
            value: Html::text(customer_name),
        },
        bilibi_ui::Fact {
            title: "Reference",
            id: "fact-reference",
            value: Html::text(list.reference.as_deref().unwrap_or("—")),
        },
        bilibi_ui::Fact {
            title: "Notes",
            id: "fact-notes",
            value: Html::text(list.notes.as_deref().unwrap_or("—")),
        },
    ];
    if let Some(reason) = &list.cancel_reason {
        fact_items.push(bilibi_ui::Fact {
            title: "Cancellation reason",
            id: "fact-cancel-reason",
            value: Html::text(reason),
        });
    }
    render(&bilibi_ui::Facts {
        id: "picking-list-facts",
        items: fact_items,
    })
}
