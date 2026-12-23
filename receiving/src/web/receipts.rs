//! Goods receipts list and over-receipt tolerance form (Bilimbi
//! `Receiving.Web.ReceiptsLive`).
use super::lists::{browse_of, columns, paged_table, realign, with_pages, TwoLineCell};
use super::{badge, capabilities, label, or_page, render, text, Core, Flash};
use crate::contributions::{RECEIPTS_PATH, RECEIVE_PATH};
use crate::{Receipt, ReceiptStatus, Settings, CONFIGURE, MANAGE_RECEIPTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BuiltinColumn, Button, ButtonVariant, Choice, ColumnsOutcome, EmptyState, Field,
    Filter, FilterToolbar, FlashMap, FlexRow, Html, ListColumns, ListSpec, ListState, RecordLink,
    RowMode, SortDir, Tab, Tabs, ToolbarControl,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const TABS: [&str; 4] = ["all", "draft", "posted", "cancelled"];
const DENIED: &str = "You do not have permission to configure receiving.";
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    with_pages(ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("kind".into(), SortDir::Asc),
            ("order".into(), SortDir::Desc),
            ("note".into(), SortDir::Asc),
            ("received".into(), SortDir::Desc),
            ("lines".into(), SortDir::Desc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("number".into()),
        filters: BTreeMap::from([("status".into(), Filter::one_of(&TABS, "all"))]),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    })
    .shared()
    .expect("goods receipts list spec")
});
fn parse(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)
}

#[derive(Template)]
#[template(path = "receipts.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    can_configure: bool,
    tolerance: String,
    set_by: Option<&'a str>,
    percent: Field,
    company_filter: Html,
    tabs: Html,
    receipts: Html,
}

pub(super) struct Receipts {
    core: Arc<Core>,
    list: ListState,
    columns: ListColumns,
    rows_changed: bool,
    can_manage: bool,
    can_configure: bool,
    framed: bool,
    percent: String,
    settings: Option<Settings>,
    set_by_label: Option<String>,
    receipts: Vec<Receipt>,
    total: i64,
    supplier_names: HashMap<i64, String>,
    companies: Vec<super::CompanyName>,
    company_query: Option<String>,
    company_search: String,
    /// The company whose tolerance is loaded. `None` is every company, and
    /// the tolerance form stays hidden.
    settings_for: Option<i64>,
    display: bilibi_datetime::DisplayContext,
    flash: Flash,
}
impl Receipts {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        Ok(Self {
            core,
            list: parse(query)?,
            columns: ListColumns::mount("receipts-table", receipt_columns())
                .map_err(|_| Error::Internal)?,
            rows_changed: true,
            can_manage: false,
            can_configure: false,
            framed,
            percent: String::new(),
            settings: None,
            set_by_label: None,
            receipts: vec![],
            total: 0,
            supplier_names: HashMap::new(),
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            settings_for: None,
            display: bilibi_datetime::DisplayContext::anonymous(),
            flash: Flash::default(),
        })
    }
    fn tab(&self) -> &str {
        self.list
            .filters
            .get("status")
            .map_or("all", String::as_str)
    }
    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let grants = capabilities(db, scope).await?;
        self.can_manage = grants.contains(MANAGE_RECEIPTS);
        self.can_configure = grants.contains(CONFIGURE);
        Ok(())
    }
    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.grants(db, scope).await?;
        self.display = self.core.display_context(db, scope).await?;
        if !self.rows_changed {
            return Ok(());
        }
        let r = &self.core.receiving;
        self.companies =
            super::allowed_companies(&self.core.purchasing, db, scope, crate::contributions::VIEW)
                .await?;
        let allowed: Vec<i64> = self.companies.iter().map(|company| company.id).collect();
        let selected = super::pick_company(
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
        if self.settings_for != selected {
            self.settings_for = selected;
            self.settings = match selected.filter(|id| *id > 0) {
                Some(company) => match r.get_settings(db, scope, company).await {
                    Ok(settings) => Some(settings),
                    Err(Error::Forbidden | Error::NotFound) => None,
                    Err(e) => return Err(e),
                },
                None => None,
            };
            self.set_by_label = match self.settings.as_ref().and_then(|s| s.set_by_user_id) {
                Some(user_id) => {
                    let names = self.core.resolve_users(db, scope, [user_id]).await?;
                    Some(super::actor_label(&names, user_id, None))
                }
                None => None,
            };
        }
        let mut page = or_page(
            r.browse_receipts(
                db,
                scope,
                &listed,
                ReceiptStatus::parse(self.tab()),
                &browse_of(&self.list),
            )
            .await,
        )?;
        if realign(&mut self.list, page.total) {
            page = or_page(
                r.browse_receipts(
                    db,
                    scope,
                    &listed,
                    ReceiptStatus::parse(self.tab()),
                    &browse_of(&self.list),
                )
                .await,
            )?;
        }
        self.total = page.total;
        self.receipts = page.rows;
        let supplier_ids: Vec<i64> = self
            .receipts
            .iter()
            .map(|receipt| receipt.supplier_id)
            .collect();
        let purchasing_companies = if supplier_ids.is_empty() {
            Vec::new()
        } else {
            super::purchasing_view_companies(&self.core.purchasing, db, scope, &listed).await?
        };
        self.supplier_names = match self
            .core
            .purchasing
            .supplier_names(db, scope, &purchasing_companies, &supplier_ids)
            .await
        {
            Ok(names) => names,
            Err(Error::Forbidden | Error::NotFound) => HashMap::new(),
            Err(error) => return Err(error),
        };
        self.columns.load(&self.receipts, |r| r.id.to_string());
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
            "receipts_grid" => {
                self.rows_changed = false;
                if let ColumnsOutcome::Sort(column) = self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                ) {
                    self.rows_changed = self.list.next_sort(&column);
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
                let posted = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                if let Some(value) = posted.get("company") {
                    self.company_query = Some(value.clone());
                }
                if let Some(value) = posted.get("company_search") {
                    self.company_search = value.clone();
                }
                self.list.apply_filters(&posted);
            }
            "save_settings" => {
                self.rows_changed = false;
                self.grants(db, scope).await?;
                if !self.can_configure {
                    self.flash.error(DENIED);
                    return Ok(());
                }
                let percent = text(payload, "settings[over_receipt_tolerance_percent]").to_owned();
                let Some(company) = self
                    .company_query
                    .as_deref()
                    .and_then(|value| value.parse::<i64>().ok())
                    .filter(|id| *id > 0 && self.companies.iter().any(|company| company.id == *id))
                else {
                    // TODO(copy): no existing sentence for a tolerance with no single company.
                    self.flash
                        .error("Choose one company before saving the over-receipt tolerance.");
                    return Ok(());
                };
                match super::calls::submit(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "save_settings",
                    crate::agent::CONFIGURE_KEY,
                    super::calls::tolerance(company, &percent),
                )
                .await?
                {
                    Ok(saved) => {
                        let shown = saved
                            .text("over_receipt_tolerance_percent")?
                            .parse::<rust_decimal::Decimal>()
                            .map_err(|_| Error::Internal)?;
                        self.flash
                            .success(format!("Over-receipt tolerance set to {shown} %."));
                        let user_id = saved.number("set_by_user_id")?;
                        let mut settings = self.settings.clone().unwrap_or_default();
                        settings.over_receipt_tolerance_percent = shown;
                        settings.set_by_user_id = Some(user_id);
                        self.settings = Some(settings);
                        let names = self.core.resolve_users(db, scope, [user_id]).await?;
                        self.set_by_label = Some(super::actor_label(&names, user_id, None));
                        self.percent.clear();
                    }
                    Err(message) => {
                        self.percent = percent;
                        self.flash.error(message);
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
    pub(super) fn render(&self) -> Result<String> {
        let actions = if self.can_manage {
            render(&Button {
                id: "receive-goods",
                href: RECEIVE_PATH,
                variant: ButtonVariant::Primary,
                body: Html::text("Receive goods"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let hrefs: Vec<_> = TABS
            .iter()
            .map(|t| {
                let mut query = self.list.to_params();
                query.insert("status".into(), (*t).into());
                query.remove("page");
                if let Some(company) = &self.company_query {
                    query.insert("company".into(), company.clone());
                }
                params::address(RECEIPTS_PATH, &query)
            })
            .collect();
        let ids: Vec<_> = TABS.iter().map(|t| format!("receipt-tab-{t}")).collect();
        let tabs = render(&Tabs {
            id: "receipt-tabs",
            label: "Receipt statuses",
            class: "mt-5",
            tabs: TABS
                .iter()
                .zip(&hrefs)
                .zip(&ids)
                .map(|((t, h), id)| Tab {
                    id,
                    ..Tab::patch(
                        h,
                        &if *t == "all" { "All".into() } else { label(t) },
                        self.tab() == *t,
                    )
                })
                .collect(),
        })?;
        let compact = self.columns.mode() == RowMode::Compact;
        let company_name = |receipt: &Receipt| {
            self.companies
                .iter()
                .find(|company| company.id == receipt.company_id)
                .map(|company| company.name.as_str())
                .unwrap_or("")
        };
        let rows = self
            .receipts
            .iter()
            .map(|r| {
                let of = r
                    .reverses_receipt_number
                    .map(|n| format!("of GR #{n}"))
                    .filter(|_| !compact);
                let by = r
                    .reversed_by_receipt_number
                    .map(|n| format!("reversed by GR #{n}"))
                    .filter(|_| !compact);
                Ok(FlexRow::new(r.id.to_string())
                    .slot("company", Html::text(company_name(r)))
                    .slot(
                        "number",
                        render(&RecordLink {
                            workspace: self.framed,
                            kind: crate::MODULE,
                            record_id: &r.id.to_string(),
                            href: &super::address(r.id),
                            class: "text-link hover:underline",
                            body: Html::text(&format!("GR #{}", r.receipt_number)),
                        })?,
                    )
                    .slot(
                        "kind",
                        render(&TwoLineCell {
                            first: Html::text(r.kind_text()),
                            second: of.as_deref(),
                        })?,
                    )
                    .slot("order", Html::text(&format!("PO #{}", r.order_number)))
                    .slot(
                        "supplier",
                        Html::text(
                            self.supplier_names
                                .get(&r.supplier_id)
                                .map(String::as_str)
                                .unwrap_or("—"),
                        ),
                    )
                    .slot(
                        "note",
                        Html::text(
                            r.supplier_reference
                                .as_deref()
                                .filter(|note| !note.is_empty())
                                .or(r
                                    .opening_reference
                                    .as_deref()
                                    .filter(|note| !note.is_empty()))
                                .unwrap_or("—"),
                        ),
                    )
                    .cell(
                        "received",
                        super::date_cell(&self.display, Some(r.received_on.as_str())),
                    )
                    .slot("lines", Html::text(&r.lines.len().to_string()))
                    .slot(
                        "status",
                        render(&TwoLineCell {
                            first: badge(r.status)?,
                            second: by.as_deref(),
                        })?,
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let searching = !self.list.search.trim().is_empty();
        let receipts = paged_table(
            "receipts-table",
            "Goods receipts",
            "receipts_grid",
            &self.columns,
            &self.list,
            rows,
            &["number", "status", "order", "supplier", "received"],
            self.total,
            EmptyState::missing(
                if searching {
                    "No goods receipts match this search."
                } else {
                    "No goods receipts here"
                },
                if searching {
                    "Try a number, an order, a supplier or a delivery note.".to_owned()
                } else if self.tab() == "all" {
                    "Receipts recorded against purchase orders appear here.".to_owned()
                } else {
                    format!("No receipt is {}.", label(self.tab()).to_lowercase())
                },
            ),
        )?;
        let selected = self.company_query.as_deref().unwrap_or("");
        let picked = self
            .companies
            .iter()
            .find(|company| company.id.to_string() == selected)
            .map(|company| Choice::new(&company.name, selected))
            .unwrap_or_else(|| Choice::new("All companies", ""));
        let form = self.list.filters_form();
        let company_filter = render(&FilterToolbar::new(
            "receipt-company-filter",
            vec![
                ToolbarControl::search(
                    "receipt-search",
                    "search",
                    "Search goods receipts",
                    form.get("search").map_or("", String::as_str),
                    "Number, order, supplier or delivery note",
                ),
                ToolbarControl::combobox(
                    "receipt-company",
                    "company",
                    "Company",
                    &picked,
                    "",
                    &self.company_search,
                    super::company_choices(
                        &self.companies,
                        &self.company_search,
                        picked.value.parse().ok(),
                        false,
                        true,
                    ),
                ),
            ],
        ))?;
        View {
            flash: self.flash.map(),
            company_filter,
            actions,
            can_configure: self.can_configure && self.settings_for.is_some(),
            tolerance: self.settings.as_ref().map_or("—".into(), |s| {
                s.over_receipt_tolerance_percent.to_string()
            }),
            set_by: self.set_by_label.as_deref(),
            percent: Field::in_form("settings", "over_receipt_tolerance_percent")
                .label("Tolerance %")
                .required()
                .value(&self.percent)
                .attr("inputmode", "decimal")
                .hint("0 to 100, up to four decimal places."),
            tabs,
            receipts,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Receipts {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(q) => {
                    self.company_query = q.get("company").cloned();
                    self.list = parse(q)?;
                }
                LiveInput::Event(p) => {
                    self.event(request.db, request.scope, request.credential, p)
                        .await?
                }
            }
            self.load(request.db, request.scope).await?;
            let mut query = self.list.to_params();
            if let Some(company) = &self.company_query {
                query.insert("company".into(), company.clone());
            }
            Ok(LiveBody {
                html: self.render()?,
                query,
                rows: self.receipts.len(),
                ..LiveBody::default()
            })
        })
    }
}

fn receipt_columns() -> Vec<BuiltinColumn> {
    let mut columns = columns(
        &[
            ("company", "Company"),
            ("number", "Number"),
            ("kind", "Kind"),
            ("order", "Order"),
            ("note", "Delivery note"),
            ("received", "Received on"),
            ("lines", "Lines"),
            ("status", "Status"),
        ],
        &[],
    );
    columns.insert(4, BuiltinColumn::new("supplier", "Supplier"));
    columns
}
