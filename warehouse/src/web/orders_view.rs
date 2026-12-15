//! Table rendering for Transfer orders and In-transit views.
use super::lists::{sort, TwoLineCell};
use super::{address, badge, format_date, render};
use crate::contributions::TRANSFER_ORDER_RECORD_KIND;
use crate::{InTransitLot, TransferOrder};
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{
    list_state::ParamNames, Button, ButtonVariant, Choice, EmptyState, Filter, FlexRow, FlexTable,
    Html, ListColumns, ListSpec, ListState, Pagination, RecordLink, RowMode, SortDir, TableEmpty,
};
use rust_decimal::Decimal;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const PAGE_SIZES: [u64; 3] = [25, 50, 100];
const VIEWS: [&str; 2] = ["orders", "in_transit"];
const STATUS_OPTIONS: [(&str, &str); 8] = [
    ("All statuses", "all"),
    ("Draft", "draft"),
    ("Partially shipped", "partially_shipped"),
    ("In transit", "in_transit"),
    ("Partially received", "partially_received"),
    ("Received", "received"),
    ("Closed", "closed"),
    ("Cancelled", "cancelled"),
];

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("route".into(), SortDir::Asc),
            ("expected".into(), SortDir::Asc),
            ("lines".into(), SortDir::Desc),
            ("in_transit".into(), SortDir::Desc),
            ("status".into(), SortDir::Asc),
            ("shipment".into(), SortDir::Asc),
            ("item".into(), SortDir::Asc),
            ("lot".into(), SortDir::Asc),
            ("shipped".into(), SortDir::Desc),
            ("received".into(), SortDir::Desc),
        ]),
        default_sort: Some("number".into()),
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 25,
        page_size_param: "per_page".into(),
        filters: BTreeMap::from([
            ("view".into(), Filter::one_of(&VIEWS, "orders")),
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "all",
                        "draft",
                        "partially_shipped",
                        "in_transit",
                        "partially_received",
                        "received",
                        "closed",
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
    .expect("transfer orders list spec")
});

pub(super) fn parse(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)
}

pub(super) fn status_choices() -> Vec<Choice> {
    STATUS_OPTIONS
        .iter()
        .map(|(lbl, val)| Choice::new(*lbl, *val))
        .collect()
}

pub(super) struct ListViewContext<'a> {
    pub list: &'a mut ListState,
    pub display: &'a DisplayContext,
    pub framed: bool,
    pub needle: &'a str,
    pub status_filter: &'a str,
    pub can_manage: bool,
    pub has_writable_company: bool,
    pub company_name: &'a dyn Fn(i64) -> &'a str,
}

pub(super) fn render_orders_table(
    ctx: &mut ListViewContext<'_>,
    columns: &ListColumns,
    orders: &[TransferOrder],
) -> Result<(Html, Html)> {
    let compact = columns.mode() == RowMode::Compact;
    let needle = ctx.needle;
    let mut filtered: Vec<&TransferOrder> = orders
        .iter()
        .filter(|o| {
            needle.is_empty()
                || format!("to-{}", o.transfer_number).contains(needle)
                || o.transfer_number.to_string().contains(needle)
                || o.source_location_code.to_lowercase().contains(needle)
                || o.destination_location_code.to_lowercase().contains(needle)
                || o.in_transit_location_code
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
                || o.reference
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
        })
        .collect();
    sort(&mut filtered, ctx.list, |a, b, col| match col {
        "company" => (ctx.company_name)(a.company_id).cmp((ctx.company_name)(b.company_id)),
        "route" => a.source_location_code.cmp(&b.source_location_code).then(
            a.destination_location_code
                .cmp(&b.destination_location_code),
        ),
        "expected" => a.expected_ship_on.cmp(&b.expected_ship_on),
        "lines" => a.lines.len().cmp(&b.lines.len()),
        "in_transit" => {
            let ta: Decimal = a.lines.iter().map(|l| l.in_transit_quantity()).sum();
            let tb: Decimal = b.lines.iter().map(|l| l.in_transit_quantity()).sum();
            ta.cmp(&tb)
        }
        "status" => a.status.as_str().cmp(b.status.as_str()),
        _ => a.transfer_number.cmp(&b.transfer_number),
    });
    let page = ctx.list.paginate(&filtered);
    let rows = page
        .entries
        .iter()
        .map(|o| {
            let in_transit: Decimal = o.lines.iter().map(|l| l.in_transit_quantity()).sum();
            let via = o
                .in_transit_location_code
                .as_ref()
                .map(|code| format!("via {code}"))
                .filter(|_| !compact);
            let route = render(&TwoLineCell {
                first: Html::text(&format!(
                    "{} -> {}",
                    o.source_location_code, o.destination_location_code
                )),
                second: via.as_deref(),
            })?;
            let expected = o
                .expected_ship_on
                .as_deref()
                .map(|d| format_date(ctx.display, d))
                .unwrap_or_else(|| "—".into());
            Ok(FlexRow::new(o.id.to_string())
                .slot("company", Html::text((ctx.company_name)(o.company_id)))
                .slot(
                    "number",
                    render(&RecordLink {
                        workspace: ctx.framed,
                        kind: TRANSFER_ORDER_RECORD_KIND,
                        record_id: &o.id.to_string(),
                        href: &address(o.id),
                        class: "text-link hover:underline",
                        body: Html::text(&format!("TO #{}", o.transfer_number)),
                    })?,
                )
                .slot("route", route)
                .slot("expected", Html::text(&expected))
                .slot("lines", Html::text(&o.lines.len().to_string()))
                .slot("in_transit", Html::text(&super::format_qty(in_transit)))
                .slot("status", badge(o.status)?))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut table = FlexTable::new("warehouse-orders-table", columns.flex_columns(), rows)
        .sorted(ctx.list.sort_by.as_deref(), ctx.list.sort_dir);
    table.event = "orders_grid";
    table.sort_event = "sort";
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.caption = "Transfer orders";
    table.framed = false;
    table.actions = false;
    if page.entries.is_empty() {
        let empty_action = if !needle.is_empty() || ctx.status_filter != "all" {
            Some(render(&Button {
                id: "warehouse-clear-filters",
                button_type: "button",
                event: "clear_filters",
                body: Html::text("Clear filters"),
                ..Button::default()
            })?)
        } else if ctx.can_manage && ctx.has_writable_company {
            Some(render(&Button {
                id: "warehouse-empty-create",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "open_order",
                body: Html::text("New transfer order"),
                ..Button::default()
            })?)
        } else {
            None
        };
        let mut empty = EmptyState::missing(
            "No transfer orders",
            if !needle.is_empty() || ctx.status_filter != "all" {
                "Clear search or status filters to see every transfer order."
            } else {
                "Create a transfer order to ship goods through an in-transit location."
            },
        );
        if let Some(btn) = empty_action {
            empty = empty.action(btn);
        }
        table.empty = Some(TableEmpty::State(empty));
    }
    let pager = render(&Pagination::new(
        "warehouse-pager",
        page.counts,
        &PAGE_SIZES,
    ))?;
    Ok((render(&table)?, pager))
}

pub(super) fn render_in_transit_table(
    ctx: &mut ListViewContext<'_>,
    columns: &ListColumns,
    in_transit: &[InTransitLot],
) -> Result<(Html, Html)> {
    let needle = ctx.needle;
    let mut filtered: Vec<&InTransitLot> = in_transit
        .iter()
        .filter(|r| {
            needle.is_empty()
                || format!("to-{}", r.transfer_number).contains(needle)
                || r.item_ref.to_lowercase().contains(needle)
                || r.lot_code
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
                || r.source_location_code.to_lowercase().contains(needle)
                || r.in_transit_location_code.to_lowercase().contains(needle)
                || r.destination_location_code.to_lowercase().contains(needle)
        })
        .collect();
    sort(&mut filtered, ctx.list, |a, b, col| match col {
        "company" => (ctx.company_name)(a.company_id).cmp((ctx.company_name)(b.company_id)),
        "shipment" => a.shipment_number.cmp(&b.shipment_number),
        "item" => a.item_ref.cmp(&b.item_ref),
        "lot" => a.lot_code.cmp(&b.lot_code),
        "route" => a.in_transit_location_code.cmp(&b.in_transit_location_code),
        "shipped" => a.shipped_quantity.cmp(&b.shipped_quantity),
        "received" => a.received_quantity.cmp(&b.received_quantity),
        "in_transit" => a.in_transit_quantity.cmp(&b.in_transit_quantity),
        _ => a.transfer_number.cmp(&b.transfer_number),
    });
    let page = ctx.list.paginate(&filtered);
    let rows = page
        .entries
        .iter()
        .map(|r| {
            Ok(FlexRow::new(r.shipment_line_id.to_string())
                .slot("company", Html::text((ctx.company_name)(r.company_id)))
                .slot(
                    "number",
                    render(&RecordLink {
                        workspace: ctx.framed,
                        kind: TRANSFER_ORDER_RECORD_KIND,
                        record_id: &r.transfer_order_id.to_string(),
                        href: &address(r.transfer_order_id),
                        class: "text-link hover:underline",
                        body: Html::text(&format!("TO #{}", r.transfer_number)),
                    })?,
                )
                .slot(
                    "shipment",
                    Html::text(&format!(
                        "SHP-{} ({})",
                        r.shipment_number,
                        format_date(ctx.display, &r.shipped_on)
                    )),
                )
                .slot("item", Html::text(&format!("{} ({})", r.item_ref, r.unit)))
                .slot("lot", Html::text(r.lot_code.as_deref().unwrap_or("—")))
                .slot(
                    "route",
                    Html::text(&format!(
                        "{} -> {} -> {}",
                        r.source_location_code,
                        r.in_transit_location_code,
                        r.destination_location_code
                    )),
                )
                .slot(
                    "shipped",
                    Html::text(&super::format_qty(r.shipped_quantity)),
                )
                .slot(
                    "received",
                    Html::text(&super::format_qty(r.received_quantity)),
                )
                .slot(
                    "in_transit",
                    Html::text(&super::format_qty(r.in_transit_quantity)),
                ))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut table = FlexTable::new("warehouse-in-transit-table", columns.flex_columns(), rows)
        .sorted(ctx.list.sort_by.as_deref(), ctx.list.sort_dir);
    table.event = "orders_grid";
    table.sort_event = "sort";
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.caption = "In transit";
    table.framed = false;
    table.actions = false;
    if page.entries.is_empty() {
        table.empty = Some(TableEmpty::State(EmptyState::missing(
            "Nothing in transit",
            "Shipped transfer quantities waiting for receipt appear here.",
        )));
    }
    let pager = render(&Pagination::new(
        "warehouse-pager",
        page.counts,
        &PAGE_SIZES,
    ))?;
    Ok((render(&table)?, pager))
}
