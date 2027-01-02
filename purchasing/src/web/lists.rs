//! Shared list helpers: SQL-paged and bounded FlexTables, built-in columns,
//! in-memory sorting for bounded and detail lists, and the two-line cell.
use super::render;
use crate::ListBrowse;
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    BuiltinColumn, EmptyState, FlexRow, FlexTable, Html, ListColumns, ListSpec, ListState,
    PageCounts, Pagination, SortDir, TableEmpty,
};
use std::cmp::Ordering;

pub(super) const PAGE_SIZES: [u64; 3] = [25, 50, 100];

/// Search and pages on a list spec. Page sizes are 25, 50 and 100.
pub(super) fn with_pages(mut spec: ListSpec) -> ListSpec {
    spec.page_sizes = PAGE_SIZES.to_vec();
    spec.default_page_size = 25;
    spec.page_size_param = "per_page".into();
    spec.omit_blank.push("search".into());
    spec
}

pub(super) fn browse_of(list: &ListState) -> ListBrowse {
    ListBrowse {
        search: list.search.clone(),
        sort: list.sort_by.clone().unwrap_or_default(),
        descending: list.sort_dir == Some(SortDir::Desc),
        offset: i64::try_from(list.offset())
            .unwrap_or(100_000_000)
            .min(100_000_000),
        limit: i64::try_from(list.page_size).unwrap_or(25).clamp(1, 100),
    }
}

/// Moves the list onto the last page when the address is past the matches.
pub(super) fn realign(list: &mut ListState, total: i64) -> bool {
    let total = u64::try_from(total.max(0)).unwrap_or(0);
    let pages = total.div_ceil(list.page_size.max(1));
    list.clamp_to_last_page(pages, true)
}

#[derive(Template)]
#[template(path = "two_line_cell.html")]
pub(super) struct TwoLineCell<'a> {
    pub(super) first: &'a str,
    pub(super) second: Option<&'a str>,
}

#[derive(Template)]
#[template(path = "second_line.html")]
struct SecondLine<'a> {
    text: &'a str,
}

/// A quieter line to put under a badge in the same cell.
pub(super) fn second_line(text: &str) -> Result<Html> {
    render(&SecondLine { text })
}

#[derive(Template)]
#[template(path = "expected_date.html")]
struct ExpectedDate<'a> {
    iso: &'a str,
    text: String,
    badge: Html,
}

/// The default date remains a separate fact on the order.
pub(super) fn next_due(
    display: &bilibi_datetime::DisplayContext,
    order: &crate::Order,
    today: jiff::civil::Date,
) -> Result<Html> {
    let lines = order.outstanding_lines();
    let Some((_, date)) = lines.first() else {
        return Ok(Html::text("—"));
    };
    let Some(iso) = *date else {
        return Ok(Html::text("Unknown"));
    };
    delivery_date(display, iso, order.is_overdue_on(today))
}

/// Supplier portal: keep the order's original default separate from buyer
/// follow-up dates.
pub(super) fn expected_delivery(
    display: &bilibi_datetime::DisplayContext,
    order: &crate::Order,
    today: jiff::civil::Date,
) -> Result<Html> {
    let Some(iso) = order.expected_on.as_deref() else {
        return Ok(Html::text("—"));
    };
    delivery_date(display, iso, header_late(order, today))
}

fn delivery_date(display: &bilibi_datetime::DisplayContext, iso: &str, late: bool) -> Result<Html> {
    let text = super::format_date(display, iso);
    if late {
        render(&ExpectedDate {
            iso,
            text,
            badge: bilibi_ui::status_badge(bilibi_ui::BadgeKind::Danger, "Overdue"),
        })
    } else {
        Ok(Html::text(&text))
    }
}

fn header_late(order: &crate::Order, today: jiff::civil::Date) -> bool {
    !order.opening
        && order.status.is_open_delivery()
        && order
            .expected_on
            .as_deref()
            .and_then(|d| d.parse::<jiff::civil::Date>().ok())
            .is_some_and(|d| d < today)
}

/// Populates the `expected` column on an order row: a typed date cell when on
/// time or closed, or the date beside the `Overdue` badge when late.
pub(super) fn with_expected(
    row: FlexRow,
    display: &bilibi_datetime::DisplayContext,
    order: &crate::Order,
    today: jiff::civil::Date,
) -> Result<FlexRow> {
    if header_late(order, today) {
        Ok(row.slot("expected", expected_delivery(display, order, today)?))
    } else {
        Ok(row.cell(
            "expected",
            super::date_cell(display, order.expected_on.as_deref()),
        ))
    }
}

/// Sortable built-in columns; `right` names the right-aligned ones.
pub(super) fn columns(columns: &[(&str, &str)], right: &[&str]) -> Vec<BuiltinColumn> {
    columns
        .iter()
        .map(|(id, label)| {
            let column = BuiltinColumn::new(id, label).sortable(id);
            if right.contains(id) {
                column.right()
            } else {
                column
            }
        })
        .collect()
}

/// Orders `rows` by the list's sort column and direction; ties keep the
/// facade's order.
pub(super) fn sort<T>(
    rows: &mut [T],
    list: &ListState,
    compare: impl Fn(&T, &T, &str) -> Ordering,
) {
    let column = list.sort_by.as_deref().unwrap_or_default();
    let descending = list.sort_dir == Some(SortDir::Desc);
    rows.sort_by(|a, b| {
        let order = compare(a, b, column);
        if descending {
            order.reverse()
        } else {
            order
        }
    });
}

pub(super) fn table(
    id: &str,
    caption: &str,
    event: &str,
    columns: &ListColumns,
    list: &ListState,
    rows: Vec<FlexRow>,
    actions: bool,
    empty: EmptyState,
) -> Result<Html> {
    let none = rows.is_empty();
    let mut table = FlexTable::new(id, columns.flex_columns(), rows)
        .sorted(list.sort_by.as_deref(), list.sort_dir);
    table.event = event;
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.caption = caption;
    table.framed = false;
    table.actions = actions;
    // The first named column is the phone card's name, then the status chip
    // (when present), then up to four key fields. Other lists keep the default.
    table.phone_columns = match id {
        "suppliers-table" | "tax-codes-table" => vec!["name", "state", "code"],
        "order-lines-table" => vec!["description", "quantity", "price", "total", "received"],
        "orders-table" => vec!["number", "status", "supplier", "total", "expected"],
        "return-lines-table" => vec!["description", "quantity", "price", "amount"],
        "request-lines-table" => vec![
            "description",
            "quantity",
            "unit",
            "estimated_unit_price",
            "item",
        ],
        _ => Vec::new(),
    };
    if none {
        table.empty = Some(TableEmpty::State(empty));
    }
    render(&table)
}

/// A searched, paged FlexTable. `phone` names the columns a phone shows first.
#[allow(clippy::too_many_arguments)]
pub(super) fn paged_table(
    id: &str,
    caption: &str,
    event: &str,
    columns: &ListColumns,
    list: &ListState,
    rows: Vec<FlexRow>,
    actions: bool,
    phone: &[&str],
    total: i64,
    empty: EmptyState,
) -> Result<Html> {
    paged_table_events(
        id, caption, event, columns, list, rows, actions, phone, total, empty, "page", "filters",
    )
}

/// The same paged table with its own pager and page-size event names, for a
/// page that shows more than one list.
pub(super) fn paged_table_events(
    id: &str,
    caption: &str,
    event: &str,
    columns: &ListColumns,
    list: &ListState,
    rows: Vec<FlexRow>,
    actions: bool,
    phone: &[&str],
    total: i64,
    empty: EmptyState,
    page_event: &str,
    filters_event: &str,
) -> Result<Html> {
    let none = rows.is_empty();
    let pager = format!("{id}-pager");
    let counts = PageCounts::new(
        list.page,
        list.page_size,
        u64::try_from(total.max(0)).unwrap_or(0),
    );
    let mut pagination = Pagination::new(&pager, counts, &PAGE_SIZES);
    pagination.page_event = page_event;
    pagination.filters_event = filters_event;
    let mut table = FlexTable::new(id, columns.flex_columns(), rows)
        .sorted(list.sort_by.as_deref(), list.sort_dir)
        .phone_columns(phone)
        .pagination(pagination);
    table.event = event;
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.caption = caption;
    table.framed = false;
    table.actions = actions;
    if none {
        table.empty = Some(TableEmpty::State(empty));
    }
    render(&table)
}

/// The header "+ Noun" button that opens a create dialog.
pub(super) fn create_action(id: &str, noun: &str, event: &str) -> Result<Html> {
    render(&bilibi_ui::CreateButton {
        noun,
        href: "",
        id,
        class: "",
        event,
        button_type: "button",
    })
}
