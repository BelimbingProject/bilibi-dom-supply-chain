//! Independent paging for read-only shipments, in company then provider order.
use super::{picking_view::instant, render, CompanyName, Core};
use crate::{ExternalShipment, ExternalShipmentQuery, ShipmentWarning};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM, params, BuiltinColumn, FlexRow, FlexTable, Html, ListColumns,
    ListSpec, ListState, PageCounts, Pagination, ToolbarControl,
};
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};
use tokio_postgres::Client;

const SIZES: &[u64] = &[5, 10, 25];

#[derive(Default)]
struct Matches {
    visible: bool,
    total: u64,
    warnings: Vec<ShipmentWarning>,
    orders: Vec<(i64, ExternalShipment)>,
}

impl Matches {
    fn warn(&mut self, warning: ShipmentWarning) {
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }
}

pub(super) struct Shipments {
    list: ListState,
    columns: ListColumns,
    matches: Matches,
    display: DisplayContext,
}

impl Shipments {
    pub fn new(query: &HashMap<String, String>) -> Result<Self> {
        static SPEC: LazyLock<std::sync::Arc<ListSpec>> = LazyLock::new(|| {
            ListSpec {
                param_prefix: "external_".into(),
                page_sizes: SIZES.to_vec(),
                default_page_size: SIZES[0],
                omit_defaults: true,
                ..Default::default()
            }
            .shared()
            .expect("external pager")
        });
        let mut list = ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
        // The two lists share only the toolbar search.
        list.search.clear();
        Ok(Self {
            list,
            // no table: the reader supplies shipment lines for comparison only.
            columns: ListColumns::mount(
                "shipment-lines",
                vec![
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("line", "Line").right(),
                    BuiltinColumn::new("ordered", "Ordered").right(),
                    BuiltinColumn::new("remaining", "Remaining").right(),
                    BuiltinColumn::new("posted", "Posted slips"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            matches: Matches::default(),
            display: DisplayContext::anonymous(),
        })
    }

    pub fn params(&self) -> HashMap<String, String> {
        self.list.to_params()
    }

    pub fn reset_page(&mut self) {
        self.list.page = 1;
    }

    pub fn search_control(&self, orders: bool, value: &str) -> ToolbarControl {
        let (id, label) = if orders {
            ("order-search", "Search orders by number or customer")
        } else {
            ("picking-search", "Search picking lists")
        };
        let search = ToolbarControl::search(id, "search", label, value, &format!("{label}…"));
        if orders && self.visible() {
            search.hint("You can also search by external order number or customer PO.")
        } else {
            search
        }
    }

    pub fn event(&mut self, payload: &Value) -> Result<()> {
        match super::text(payload, "type") {
            "external_page" => self
                .list
                .put_page(payload.get("page").and_then(Value::as_str)),
            "external_size" => {
                let values =
                    params::form_values_checked(payload, FILTERS_FORM, params::FIELD_LIMIT)
                        .map_err(Error::refused)?;
                self.list.apply_filters(&values);
                self.list.search.clear();
            }
            "shipment_grid" => {
                let values = params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                self.columns.handle(&values);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn visible(&self) -> bool {
        self.matches.visible
    }
    pub fn rows(&self) -> usize {
        self.matches.orders.len()
    }
    pub fn uncertain(&self) -> bool {
        !self.matches.warnings.is_empty()
    }

    pub async fn load(
        &mut self,
        core: &Core,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        search: &str,
    ) -> Result<()> {
        self.matches = Matches::default();
        if core.warehouse.shipments.is_none() || companies.is_empty() {
            return Ok(());
        }
        let client = db.get().await?;
        let mut matches = self.lookup(core, client, scope, companies, search).await?;
        if self
            .list
            .clamp_to_last_page(matches.total.div_ceil(self.list.page_size.max(1)), true)
            && matches.total > 0
        {
            matches = self.lookup(core, client, scope, companies, search).await?;
        }
        if !matches.orders.is_empty() {
            let locale = core.locales.resolve(&**client, scope, None).await?.locale;
            self.display = core.display.display(&**client, scope, None, locale).await?;
        }
        self.matches = matches;
        Ok(())
    }

    async fn lookup(
        &self,
        core: &Core,
        client: &Client,
        scope: &Scope,
        companies: &[i64],
        search: &str,
    ) -> Result<Matches> {
        let mut found = Matches::default();
        let size = self.list.page_size.max(1);
        for &company_id in companies {
            let offset = self
                .list
                .offset()
                .min(i64::MAX as u64)
                .saturating_sub(found.total);
            let mut query = ExternalShipmentQuery {
                company_id,
                search,
                page: (offset / size).saturating_add(1),
                page_size: size,
            };
            let Some(page) = core
                .warehouse
                .external_shipments(client, scope, query)
                .await?
            else {
                continue;
            };
            found.visible = true;
            if let Some(warning) = page.warning {
                found.warn(warning);
            }
            found.total = found.total.saturating_add(page.total);
            let needed = size
                .saturating_sub(found.orders.len() as u64)
                .min(page.total.saturating_sub(offset));
            if needed == 0 {
                continue;
            }
            let skip = (offset % size) as usize;
            let mut orders: Vec<_> = page
                .orders
                .into_iter()
                .skip(skip)
                .take(needed as usize)
                .collect();
            // A combined page can start partway through a company's page.
            if skip > 0 && orders.len() < needed as usize {
                query.page = query.page.saturating_add(1);
                if let Some(next) = core
                    .warehouse
                    .external_shipments(client, scope, query)
                    .await?
                {
                    if let Some(warning) = next.warning {
                        found.warn(warning);
                    }
                    orders.extend(next.orders.into_iter().take(needed as usize - orders.len()));
                }
            }
            if orders.len() < needed as usize {
                found.warn(ShipmentWarning::Incomplete);
            }
            found
                .orders
                .extend(orders.into_iter().map(|order| (company_id, order)));
        }
        Ok(found)
    }

    pub fn warnings(&self) -> Vec<&'static str> {
        self.matches
            .warnings
            .iter()
            .map(|w| match w {
                ShipmentWarning::Unavailable => {
                    "The shipment comparison is unavailable. Try again later."
                }
                ShipmentWarning::Stale => "The shipment comparison may be out of date.",
                ShipmentWarning::Incomplete => "The shipment comparison is incomplete.",
            })
            .collect()
    }

    pub fn jump(&self) -> Result<Html> {
        if self.rows() == 0 {
            return Ok(Html::EMPTY);
        }
        render(&bilibi_ui::Button {
            id: "show-external-shipments",
            href: "#external-shipments",
            body: Html::text(&format!("External shipments ({})", self.matches.total)),
            ..Default::default()
        })
    }

    pub fn render(&self, companies: &[CompanyName]) -> Result<Html> {
        if self.rows() == 0 {
            return Ok(Html::EMPTY);
        }
        let cards = self
            .matches
            .orders
            .iter()
            .enumerate()
            .map(|(index, (company_id, order))| {
                let id = format!("external-shipment-{index}");
                let rows = order
                    .lines
                    .iter()
                    .map(|line| {
                        let qty =
                            |value| format!("{} {}", bilibi_locale::quantity(value), line.unit);
                        let posted = line
                            .posted_slips
                            .iter()
                            .map(|s| format!("{} · {}", s.number, qty(s.quantity)))
                            .collect::<Vec<_>>();
                        FlexRow::new(line.number.to_string())
                            .slot("line", Html::text(&line.number.to_string()))
                            .slot("item", Html::text(&line.item))
                            .slot("ordered", Html::text(&qty(line.ordered)))
                            .slot("remaining", Html::text(&qty(line.remaining)))
                            .slot(
                                "posted",
                                Html::text(&if posted.is_empty() {
                                    "—".into()
                                } else {
                                    posted.join(", ")
                                }),
                            )
                    })
                    .collect();
                let table_id = format!("{id}-lines");
                let mut table = FlexTable::new(&table_id, self.columns.flex_columns(), rows)
                    .phone_columns(&["item", "line", "ordered", "remaining", "posted"]);
                table.event = "shipment_grid";
                table.caption = "Shipment lines";
                table.actions = false;
                self.columns.apply_to(&mut table);
                Ok(Card {
                    company: companies
                        .iter()
                        .find(|c| c.id == *company_id)
                        .map_or("", |c| &c.name),
                    order,
                    read: instant(&self.display, format!("{id}-read"), order.read_at)?,
                    compared: order
                        .compared_at
                        .map(|time| instant(&self.display, format!("{id}-compared"), time))
                        .transpose()?,
                    lines: render(&table)?,
                    id,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let counts = PageCounts::new(self.list.page, self.list.page_size, self.matches.total);
        let mut pager = Pagination::new("external-pager", counts, SIZES);
        pager.page_event = "external_page";
        pager.filters_event = "external_size";
        render(&Section {
            cards,
            pager: render(&pager)?,
        })
    }
}

#[derive(Template)]
#[template(path = "external_shipments.html")]
struct Section<'a> {
    cards: Vec<Card<'a>>,
    pager: Html,
}

struct Card<'a> {
    id: String,
    company: &'a str,
    order: &'a ExternalShipment,
    read: Html,
    compared: Option<Html>,
    lines: Html,
}
