//! Shared FlexTable helpers, sorting and two-line cells for Warehouse pages.
use super::render;
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_ui::{
    list_state::ParamNames, params, BuiltinColumn, ColumnType, ColumnsOutcome, EmptyState, FlexRow,
    FlexTable, Html, ListColumns, ListSpec, ListState, SortDir, TableEmpty,
};
use serde_json::Value;
use std::{cmp::Ordering, collections::HashMap};

#[derive(Template)]
#[template(path = "two_line_cell.html")]
pub(super) struct TwoLineCell<'a> {
    pub(super) first: Html,
    pub(super) second: Option<&'a str>,
}

pub(super) fn columns(columns: &[(&str, &str)], right: &[&str]) -> Vec<BuiltinColumn> {
    columns
        .iter()
        .map(|(id, label)| {
            let mut column = BuiltinColumn::new(id, label).sortable(id);
            if right.contains(id) {
                column.kind = ColumnType::Decimal;
                column = column.right();
            }
            column
        })
        .collect()
}

pub(super) fn browse(list: &ListState) -> crate::list_page::Browse {
    crate::list_page::Browse {
        search: list.search.clone(),
        sort: list.sort_by.clone().unwrap_or_default(),
        descending: list.sort_dir == Some(SortDir::Desc),
        offset: i64::try_from(list.offset())
            .unwrap_or(100_000_000)
            .min(100_000_000),
        limit: i64::try_from(list.page_size.max(1))
            .unwrap_or(25)
            .clamp(1, 100),
    }
}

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

pub(super) struct Table<'a> {
    pub(super) id: &'a str,
    pub(super) caption: &'a str,
    pub(super) event: &'a str,
    pub(super) columns: &'a ListColumns,
    pub(super) list: &'a ListState,
}

impl Table<'_> {
    pub(super) fn render_with_phone(
        &self,
        rows: Vec<FlexRow>,
        empty: EmptyState,
        phone_columns: &[&str],
        phone_table: bool,
    ) -> Result<Html> {
        let none = rows.is_empty();
        let mut table = FlexTable::new(self.id, self.columns.flex_columns(), rows)
            .sorted(self.list.sort_by.as_deref(), self.list.sort_dir);
        if phone_table {
            table = table.phone_table();
        }
        if !phone_columns.is_empty() {
            table = table.phone_columns(phone_columns);
        }
        table.event = self.event;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.caption = self.caption;
        table.framed = false;
        table.actions = false;
        if none {
            table.empty = Some(TableEmpty::State(empty));
        }
        render(&table)
    }
}

pub(super) struct Grid {
    pub(super) columns: ListColumns,
    pub(super) list: ListState,
    id: &'static str,
    event: &'static str,
}

impl Grid {
    pub(super) fn new(
        id: &'static str,
        event: &'static str,
        prefix: &str,
        cols: &[(&str, &str)],
        right: &[&str],
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let spec = ListSpec {
            sortable: cols
                .iter()
                .map(|(id, _)| ((*id).into(), SortDir::Asc))
                .collect(),
            default_sort: Some(cols[0].0.into()),
            param_names: ParamNames {
                sort_by: format!("{prefix}_sort"),
                sort_dir: format!("{prefix}_dir"),
                ..ParamNames::default()
            },
            omit_defaults: true,
            ..ListSpec::default()
        }
        .shared()
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            columns: ListColumns::mount(id, columns(cols, right)).map_err(|_| Error::Internal)?,
            list: ListState::parse(query, spec).map_err(|_| Error::Internal)?,
            id,
            event,
        })
    }

    pub(super) fn event(&mut self, payload: &Value) -> Result<()> {
        if let ColumnsOutcome::Sort(c) = self.columns.handle(
            &params::string_values_checked(payload, params::FIELD_LIMIT).map_err(Error::refused)?,
        ) {
            self.list.next_sort(&c);
        }
        Ok(())
    }

    pub(super) fn params(&mut self, query: &HashMap<String, String>) -> Result<()> {
        self.list = ListState::parse(query, std::sync::Arc::new(self.list.spec().clone()))
            .map_err(|_| Error::Internal)?;
        Ok(())
    }

    pub(super) fn table(
        &self,
        caption: &str,
        rows: Vec<FlexRow>,
        empty: EmptyState,
    ) -> Result<Html> {
        self.table_phone(caption, rows, empty, &[])
    }

    pub(super) fn table_phone(
        &self,
        caption: &str,
        rows: Vec<FlexRow>,
        empty: EmptyState,
        phone_columns: &[&str],
    ) -> Result<Html> {
        Table {
            id: self.id,
            caption,
            event: self.event,
            columns: &self.columns,
            list: &self.list,
        }
        .render_with_phone(rows, empty, phone_columns, false)
    }

    pub(super) fn table_phone_table(
        &self,
        caption: &str,
        rows: Vec<FlexRow>,
        empty: EmptyState,
        phone_columns: &[&str],
    ) -> Result<Html> {
        Table {
            id: self.id,
            caption,
            event: self.event,
            columns: &self.columns,
            list: &self.list,
        }
        .render_with_phone(rows, empty, phone_columns, true)
    }
}
