//! Goods receipts list and over-receipt tolerance form (Bilimbi
//! `Receiving.Web.ReceiptsLive`).
use super::lists::{columns, sort, Table, TwoLineCell};
use super::{badge, capabilities, label, or_empty, render, text, Core, Flash};
use crate::contributions::{RECEIPTS_PATH, RECEIVE_PATH};
use crate::{Receipt, ReceiptQuery, ReceiptStatus, Settings, CONFIGURE, MANAGE_RECEIPTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, ButtonVariant, Choice, ColumnsOutcome, EmptyState, Field, Filter,
    FilterToolbar, FlashMap, FlexRow, Html, ListColumns, ListSpec, ListState, RecordLink, RowMode,
    SortDir, Tab, Tabs, ToolbarControl,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const TABS: [&str; 4] = ["all", "draft", "posted", "cancelled"];
const DENIED: &str = "You do not have permission to configure receiving.";
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("kind".into(), SortDir::Asc),
            ("order".into(), SortDir::Desc),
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
    }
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
            columns: ListColumns::mount(
                "receipts-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Number"),
                        ("kind", "Kind"),
                        ("order", "Order"),
                        ("received", "Received on"),
                        ("lines", "Lines"),
                        ("status", "Status"),
                    ],
                    &[],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            can_manage: false,
            can_configure: false,
            framed,
            percent: String::new(),
            settings: None,
            set_by_label: None,
            receipts: vec![],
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
        self.receipts = or_empty(
            r.list_receipts_in(
                db,
                scope,
                &listed,
                ReceiptQuery {
                    status: ReceiptStatus::parse(self.tab()),
                    ..ReceiptQuery::default()
                },
            )
            .await,
        )?;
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
                    self.list.next_sort(&column);
                }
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
                let mut query = HashMap::from([("status".into(), (*t).into())]);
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
        let mut receipts: Vec<_> = self.receipts.iter().collect();
        let company_name = |receipt: &Receipt| {
            self.companies
                .iter()
                .find(|company| company.id == receipt.company_id)
                .map(|company| company.name.as_str())
                .unwrap_or("")
        };
        sort(&mut receipts, &self.list, |a, b, c| match c {
            "company" => company_name(a).cmp(company_name(b)),
            "kind" => a.kind_text().cmp(b.kind_text()),
            "order" => a.order_number.cmp(&b.order_number),
            "received" => a.received_on.cmp(&b.received_on),
            "lines" => a.lines.len().cmp(&b.lines.len()),
            "status" => a.status.as_str().cmp(b.status.as_str()),
            _ => a.receipt_number.cmp(&b.receipt_number),
        });
        let rows = receipts
            .into_iter()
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
        let receipts = Table {
            id: "receipts-table",
            caption: "Goods receipts",
            event: "receipts_grid",
            columns: &self.columns,
            list: &self.list,
        }
        .render(
            rows,
            EmptyState::missing(
                "No goods receipts here",
                if self.tab() == "all" {
                    "Receipts recorded against purchase orders appear here.".into()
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
        let company_filter = render(&FilterToolbar::new(
            "receipt-company-filter",
            vec![ToolbarControl::combobox(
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
            )],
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
