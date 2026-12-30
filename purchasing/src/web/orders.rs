//! Purchase orders list and draft form (Bilimbi `Purchasing.Web.OrdersLive`).
use super::line_editor::{refusal_text, LineEditor};
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::{can, can_open_approval_rules, capabilities, id, or_empty, render, text, Core, Flash};
use crate::contributions::ORDERS_PATH;
use crate::{
    ListPage, NewOrder, Order, OrderStatus, PriceAgreement, Supplier, TaxCode, MANAGE_ORDERS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, Button, Choice, ColumnsOutcome, Combobox, EmptyState, Field, Filter,
    FilterToolbar, FlashMap, FlexRow, Html, InputKind, ListColumns, ListSpec, ListState,
    RecordLink, SortDir, StatusKind, ToolbarControl,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

mod due;
mod lines;
mod tabs;
use lines::LINES;
pub(super) use lines::{
    draft_order_lines, paste_order_lines, take_order_lines, LineGuide, ORDER_LINE_FIELDS,
};
use tabs::TABS;

const DELIVERY_FILTERS: [&str; 2] = ["all", "overdue"];
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    with_pages(ListSpec {
        sortable: BTreeMap::from([
            ("company".into(), SortDir::Asc),
            ("number".into(), SortDir::Desc),
            ("reference".into(), SortDir::Asc),
            ("supplier".into(), SortDir::Asc),
            ("lines".into(), SortDir::Desc),
            ("total".into(), SortDir::Desc),
            ("expected".into(), SortDir::Asc),
            ("next_due".into(), SortDir::Asc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("number".into()),
        filters: BTreeMap::from([
            ("status".into(), Filter::one_of(&TABS, "all")),
            ("delivery".into(), Filter::one_of(&DELIVERY_FILTERS, "all")),
        ]),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    })
    .shared()
    .expect("purchase orders list spec")
});
fn parse(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)
}
pub(super) fn label(status: &str) -> String {
    let words = status.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(chars).collect()
    })
}
pub(super) fn badge(status: OrderStatus) -> Result<Html> {
    render(&Badge::status(
        match status {
            OrderStatus::Submitted | OrderStatus::PartiallyReceived => BadgeKind::Warning,
            OrderStatus::Approved | OrderStatus::Sent => BadgeKind::Success,
            OrderStatus::Cancelled => BadgeKind::Danger,
            _ => BadgeKind::Neutral,
        },
        &label(status.as_str()),
    ))
}
pub(super) fn supplier(order: &Order) -> &str {
    order
        .supplier
        .as_ref()
        .map_or("the supplier", |s| s.name.as_str())
}
pub(super) fn address(id: i64) -> String {
    format!("{ORDERS_PATH}/{id}")
}
#[derive(Template)]
#[template(path = "orders.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    fields: Vec<Html>,
    notes: Field,
    custom: Vec<Html>,
    item_ref_suggestions: Vec<String>,
    lines: Html,
    company: Html,
    company_filter: Html,
    tabs: Html,
    orders: Html,
}
pub(super) struct Orders {
    core: Arc<Core>,
    list: ListState,
    columns: ListColumns,
    rows_changed: bool,
    can_manage: bool,
    can_manage_rules: bool,
    currency: Combobox,
    creating: bool,
    framed: bool,
    form: HashMap<String, String>,
    lines: LineEditor,
    definitions: Vec<bilibi_custom_fields::Definition>,
    custom_controls: Vec<Html>,
    orders: Vec<crate::OrderDelivery>,
    total: i64,
    companies: Vec<super::CompanyName>,
    /// `None` when the request did not name `company`. `Some("")` lists every
    /// allowed company. Never stores company 0.
    company_query: Option<String>,
    company_search: String,
    suppliers: Vec<Supplier>,
    taxes: Vec<TaxCode>,
    agreements: Vec<PriceAgreement>,
    /// The currency last filled in, so a buyer can change it and keep that choice.
    currency_fill: CurrencyFill,
    display: bilibi_datetime::DisplayContext,
    today: jiff::civil::Date,
    flash: Flash,
    redirect: Option<(String, String)>,
}
impl Orders {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        Ok(Self {
            core,
            list: parse(query)?,
            columns: ListColumns::mount(
                "orders-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Number"),
                        ("reference", "Reference"),
                        ("supplier", "Supplier"),
                        ("lines", "Lines"),
                        ("total", "Total"),
                        ("next_due", "Next due"),
                        ("expected", "Default date"),
                        ("status", "Status"),
                    ],
                    &["total"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            can_manage: false,
            can_manage_rules: false,
            currency: Combobox::default(),
            creating: false,
            framed,
            form: HashMap::new(),
            lines: LineEditor::new(&LINES),
            definitions: Vec::new(),
            custom_controls: Vec::new(),
            orders: vec![],
            total: 0,
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            suppliers: vec![],
            taxes: vec![],
            agreements: vec![],
            currency_fill: CurrencyFill::default(),
            display: bilibi_datetime::DisplayContext::anonymous(),
            today: jiff::civil::Date::ZERO,
            flash: Flash::default(),
            redirect: None,
        })
    }
    fn tab(&self) -> &str {
        self.list
            .filters
            .get("status")
            .map_or("all", String::as_str)
    }
    fn overdue_only(&self) -> bool {
        self.list
            .filters
            .get("delivery")
            .is_some_and(|value| value == "overdue")
    }
    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let granted = capabilities(db, &self.core, scope).await?;
        self.can_manage = granted.contains(MANAGE_ORDERS);
        self.can_manage_rules = can_open_approval_rules(&granted);
        self.display = self.core.display_context(db, scope).await?;
        let current = scope.current_company().map(|id| id.get());
        self.today = super::today(db, scope.tenant(), current).await?;
        self.definitions = if self.can_manage {
            crate::custom::definitions(db, scope, crate::custom::ORDER).await?
        } else {
            Vec::new()
        };
        self.custom_controls =
            crate::custom::controls(db, scope, "order", &self.form, &self.definitions).await?;
        if !self.rows_changed {
            self.load_form_company(db, scope).await?;
            return Ok(());
        }
        let p = &self.core.purchasing;
        self.companies = super::allowed_companies(p, db, scope, crate::VIEW).await?;
        let allowed: Vec<i64> = self.companies.iter().map(|company| company.id).collect();
        let selected = super::pick_company(
            self.company_query.is_some(),
            self.company_query.as_deref().unwrap_or(""),
            current,
            &allowed,
        );
        self.company_query = Some(selected.map(|id| id.to_string()).unwrap_or_default());
        let listed = match selected {
            Some(id) => vec![id],
            None => allowed,
        };
        let mut page = self.page(db, scope, &listed).await?;
        if realign(&mut self.list, page.total) {
            page = self.page(db, scope, &listed).await?;
        }
        self.total = page.total;
        self.orders = page.rows;
        self.load_form_company(db, scope).await?;
        self.columns
            .load(&self.orders, |row| row.order.id.to_string());
        Ok(())
    }
    async fn page(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        companies: &[i64],
    ) -> Result<ListPage<crate::OrderDelivery>> {
        let p = &self.core.purchasing;
        let filter = if self.overdue_only() {
            crate::DeliveryFilter::Overdue
        } else {
            crate::DeliveryFilter::All
        };
        let browse = browse_of(&self.list);
        let status = OrderStatus::parse(self.tab());
        super::or_page(
            p.order_deliveries(db, scope, companies, status, filter, &browse)
                .await,
        )
    }
    /// Suppliers and tax codes follow the company chosen on the draft, not the
    /// list filter. Archived companies are not writable.
    async fn load_form_company(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        if !self.can_manage || !self.creating {
            self.suppliers.clear();
            self.taxes.clear();
            self.agreements.clear();
            return Ok(());
        }
        if self.currency.options.is_empty() {
            self.currency = crate::request_approval::currencies()?
                .combobox(
                    &**db.get().await?,
                    scope,
                    "order-currency",
                    "order[currency_code]",
                    "Currency",
                )
                .await?;
        }
        let writable: Vec<i64> = self
            .companies
            .iter()
            .filter(|company| company.id > 0 && !company.archived)
            .map(|company| company.id)
            .collect();
        if !self.form.contains_key("order[company_id]") {
            let selected = super::pick_company(
                self.company_query.is_some(),
                self.company_query.as_deref().unwrap_or(""),
                scope.current_company().map(|id| id.get()),
                &writable,
            );
            if let Some(company) = selected {
                self.form
                    .insert("order[company_id]".into(), company.to_string());
            }
        }
        let company = self
            .form
            .get("order[company_id]")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| writable.contains(id));
        let Some(company) = company else {
            self.suppliers.clear();
            self.taxes.clear();
            self.agreements.clear();
            return Ok(());
        };
        let p = &self.core.purchasing;
        self.suppliers = or_empty(p.list_suppliers(db, scope, company, true).await)?;
        self.taxes = or_empty(p.list_tax_codes(db, scope, company, true).await)?;
        let supplier_id = self
            .form
            .get("order[supplier_id]")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0 && self.suppliers.iter().any(|s| s.id == *id));
        self.agreements = match supplier_id {
            Some(supplier) => or_empty(
                p.list_price_agreements(db, scope, company, Some(supplier), crate::MAX_LIMIT)
                    .await,
            )?
            .into_iter()
            .filter(|agreement| agreement.active)
            .collect(),
            None => Vec::new(),
        };
        self.fill_currency(db, scope, company, supplier_id).await?;
        Ok(())
    }
    /// The supplier's own currency when that company recorded one, otherwise
    /// the buying company's. A currency the buyer already changed stays until
    /// the company or supplier changes.
    async fn fill_currency(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company: i64,
        supplier_id: Option<i64>,
    ) -> Result<()> {
        let supplier_code = match supplier_id {
            Some(id) => self.supplier_currency(db, scope, id).await?,
            None => None,
        };
        let company_code = crate::request_approval::base_currency(
            &**db.get().await?,
            scope,
            company,
        )
        .await?
        .map(|currency| currency.code)
        .unwrap_or_default();
        let next = CurrencyFill {
            company_id: company,
            supplier_id: supplier_id.unwrap_or(0),
            suggested: supplier_code.unwrap_or(company_code),
        };
        let current = self
            .form
            .get("order[currency_code]")
            .map(String::as_str)
            .unwrap_or("");
        if let Some(code) = fill_order_currency(current, &self.currency_fill, &next) {
            self.form.insert("order[currency_code]".into(), code);
        }
        self.currency_fill = next;
        Ok(())
    }
    /// The currency recorded on the supplier's company. A supplier with no
    /// linked company, or none of its own, has none.
    async fn supplier_currency(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        supplier_id: i64,
    ) -> Result<Option<String>> {
        let Some(party_id) = self.suppliers.iter().find_map(|supplier| {
            (supplier.id == supplier_id && supplier.party_kind.as_deref() == Some("company"))
                .then_some(supplier.party_id)
                .flatten()
                .filter(|id| *id > 0)
        }) else {
            return Ok(None);
        };
        let org = bilibi_party_ids::OrganisationId::new(party_id).map_err(|_| Error::Invalid)?;
        match crate::request_approval::currencies()?
            .own_base(&**db.get().await?, scope, org)
            .await
        {
            Ok(currency) => Ok(currency.map(|currency| currency.code)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "orders_grid" => {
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
            "open_order" | "close_order" => {
                self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
                self.rows_changed = false;
                if !self.can_manage {
                    self.creating = false;
                    self.flash.forbidden("draft purchase orders");
                } else {
                    self.creating = text(payload, "type") == "open_order";
                }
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
            "order_form" => {
                self.rows_changed = false;
                let previous = self.form.get("order[company_id]").cloned();
                self.capture_order(payload);
                if previous.as_deref() != self.form.get("order[company_id]").map(String::as_str) {
                    self.form.remove("order[supplier_id]");
                    self.form.retain(|key, _| !key.contains("[tax_code_id]"));
                }
            }
            "add_order_line" | "remove_order_line" | "paste_order_lines" => {
                self.rows_changed = false;
                self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
                if !self.can_manage {
                    self.creating = false;
                    self.flash.forbidden("draft purchase orders");
                    return Ok(());
                }
                let sentence = match text(payload, "type") {
                    "add_order_line" => self.lines.add().err(),
                    "remove_order_line" => {
                        if let Ok(row) = text(payload, "line").parse::<u32>() {
                            self.lines.remove(&mut self.form, row);
                        }
                        None
                    }
                    _ => self.paste_lines().err(),
                };
                match sentence {
                    Some(sentence) => self.flash.error(sentence),
                    None if text(payload, "type") == "paste_order_lines" => {
                        self.flash = Default::default()
                    }
                    None => {}
                }
            }
            "save_order" => {
                self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
                if !self.can_manage {
                    self.flash.forbidden("draft purchase orders");
                    return Ok(());
                }
                self.capture_order(payload);
                let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
                let lines = take_order_lines(&mut self.lines, &self.form);
                let input = NewOrder {
                    supplier_id: id(payload, "order[supplier_id]"),
                    currency_code: value("order[currency_code]"),
                    reference: value("order[reference]"),
                    notes: value("order[notes]"),
                    deliver_to: value("order[deliver_to]"),
                    expected_on: value("order[expected_on]"),
                    lines,
                    charges: Vec::new(),
                    custom_fields: crate::custom::patch(&self.form, "order", &self.definitions),
                };
                let company = self
                    .form
                    .get("order[company_id]")
                    .and_then(|value| value.parse::<i64>().ok())
                    .filter(|id| {
                        self.companies
                            .iter()
                            .any(|company| company.id == *id && company.id > 0 && !company.archived)
                    });
                let Some(company) = company else {
                    self.creating = true;
                    // TODO(copy): no existing sentence for a draft with no company.
                    self.flash
                        .error("Choose a company for this purchase order.");
                    return Ok(());
                };
                match super::calls::submit_fields(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "save_order",
                    crate::agent_operations::orders::CREATE,
                    super::calls::order(company, &input),
                )
                .await?
                {
                    Ok(saved) => {
                        self.creating = false;
                        self.redirect = Some((
                            address(saved.number("id")?),
                            format!(
                                "Purchase order {} saved as a draft.",
                                saved.number("order_number")?
                            ),
                        ))
                    }
                    Err(fields) => {
                        self.creating = true;
                        self.flash.error(refusal_text(&fields));
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
    pub(super) fn render(&self) -> Result<String> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let field = |name: &str, title: &str| {
            Field::in_form("order", name)
                .label(title)
                .value(value(&format!("order[{name}]")))
        };
        let company_id = value("order[company_id]");
        let mut company_combo = Combobox::new("order-company", "order[company_id]")
            .label("Company")
            .value(&company_id)
            .options(super::company_choices(
                &self.companies,
                "",
                company_id.parse().ok(),
                true,
                false,
            ));
        company_combo.attrs.required = true;
        let company = render(&company_combo)?;
        let mut supplier = Combobox::new("order-supplier", "order[supplier_id]")
            .label("Supplier")
            .value(value("order[supplier_id]"))
            .options(
                self.suppliers
                    .iter()
                    .map(|s| Choice::new(&s.name, s.id.to_string()).detail(&s.code))
                    .collect(),
            );
        supplier.attrs.required = true;
        if self.suppliers.is_empty() {
            supplier = supplier.hint("Add an active supplier in Suppliers.");
        }
        let mut currency = self.currency.clone().value(value("order[currency_code]"));
        currency.attrs.required = true;
        let fields = vec![
            render(&supplier)?,
            render(&currency)?,
            render(&field("reference", "Supplier reference"))?,
            render(&field("deliver_to", "Deliver to").attr("maxlength", "500"))?,
            render(&field("expected_on", "Expected delivery").kind(InputKind::Date))?,
        ];
        let today = self.today.to_string();
        let currency = value("order[currency_code]");
        let has_supplier = self
            .form
            .get("order[supplier_id]")
            .and_then(|raw| raw.parse::<i64>().ok())
            .is_some_and(|id| id > 0 && self.suppliers.iter().any(|s| s.id == id));
        let item_ref_suggestions =
            super::order_prices::item_ref_suggestions(&self.agreements, &currency, &today);
        let lines = self.draft_lines(LineGuide {
            item_ref_suggestions: &item_ref_suggestions,
            currency: &currency,
            today: &today,
            has_supplier,
        })?;
        let tabs = self.tabs()?;
        let company_name = |order: &Order| {
            self.companies
                .iter()
                .find(|company| company.id == order.company_id)
                .map(|company| company.name.as_str())
                .unwrap_or("")
        };
        let rows = self
            .orders
            .iter()
            .map(|delivery| {
                let o = &delivery.order;
                let row = FlexRow::new(o.id.to_string())
                    .slot("company", Html::text(company_name(o)))
                    .slot(
                        "number",
                        render(&RecordLink {
                            workspace: self.framed,
                            kind: crate::MODULE,
                            record_id: &o.id.to_string(),
                            href: &address(o.id),
                            class: "text-link hover:underline",
                            body: Html::text(&format!("PO #{}", o.order_number)),
                        })?,
                    )
                    .slot(
                        "reference",
                        Html::text(
                            o.reference
                                .as_deref()
                                .or(o.opening_reference.as_deref())
                                .unwrap_or("—"),
                        ),
                    )
                    .slot(
                        "supplier",
                        Html::text(o.supplier.as_ref().map_or("—", |s| &s.name)),
                    )
                    .slot("lines", Html::text(&o.lines.len().to_string()))
                    .slot(
                        "total",
                        Html::text(&format!(
                            "{} {}",
                            bilibi_locale::money(o.total, o.minor_units),
                            o.currency_code
                        )),
                    )
                    .slot("status", {
                        let mut status = badge(o.status)?;
                        if o.opening {
                            status.push(&super::lists::second_line("Opening order")?);
                        }
                        status
                    });
                Ok(row
                    .slot("next_due", due::cell(&self.display, delivery)?)
                    .cell(
                        "expected",
                        super::date_cell(&self.display, o.expected_on.as_deref()),
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let searching = !self.list.search.trim().is_empty();
        let orders = paged_table(
            "orders-table",
            "Purchase orders",
            "orders_grid",
            &self.columns,
            &self.list,
            rows,
            false,
            &[
                "number",
                "status",
                "next_due",
                "supplier",
                "expected",
                "total",
                "reference",
            ],
            self.total,
            {
                let mut empty = EmptyState::missing(
                    if searching {
                        "No purchase orders match this search."
                    } else if self.overdue_only() {
                        "No overdue purchase orders."
                    } else if matches!(self.tab(), "all" | "draft") {
                        "No purchase orders yet"
                    } else {
                        "No purchase orders here"
                    },
                    if searching {
                        "Try a number, a reference or a supplier.".to_owned()
                    } else if self.overdue_only() {
                        "A sent or partially received order is overdue when an outstanding line is late."
                            .to_owned()
                    } else if matches!(self.tab(), "all" | "draft") {
                        String::new()
                    } else {
                        format!("No order is {}.", label(self.tab()).to_lowercase())
                    },
                );
                if self.can_manage
                    && !searching
                    && !self.overdue_only()
                    && matches!(self.tab(), "all" | "draft")
                {
                    empty.action = super::lists::create_action(
                        "empty-open-order",
                        "Purchase order",
                        "open_order",
                    )?;
                }
                empty
            },
        )?;
        let selected = self.company_query.as_deref().unwrap_or("");
        let mut actions = Html::EMPTY;
        if self.can_manage_rules {
            let mut rules_query =
                HashMap::from([("case".to_owned(), crate::ORDER_APPROVAL_CASE.to_owned())]);
            if !selected.is_empty() {
                rules_query.insert("company".to_owned(), selected.to_owned());
            }
            let rules_href = params::address("/workflow/approval-rules", &rules_query);
            actions.push(&render(&Button {
                id: "order-approval-rules",
                href: &rules_href,
                body: Html::text("Approval rules"),
                ..Button::default()
            })?);
        }
        if self.can_manage {
            actions.push(&super::lists::create_action(
                "open-order",
                "Purchase order",
                "open_order",
            )?);
        }
        let picked = self
            .companies
            .iter()
            .find(|company| company.id.to_string() == selected)
            .map(|company| Choice::new(&company.name, selected))
            .unwrap_or_else(|| Choice::new("All companies", ""));
        let form = self.list.filters_form();
        let company_filter = render(&FilterToolbar::new(
            "order-filters",
            vec![
                ToolbarControl::search(
                    "order-search",
                    "search",
                    "Search purchase orders",
                    form.get("search").map_or("", String::as_str),
                    "Number, reference or supplier",
                ),
                ToolbarControl::select(
                    "order-delivery-filter",
                    "delivery",
                    "Delivery",
                    form.get("delivery").map_or("all", String::as_str),
                    vec![
                        Choice::new("All deliveries", "all"),
                        Choice::new("Overdue", "overdue"),
                    ],
                ),
                ToolbarControl::combobox(
                    "order-company-filter",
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
            actions,
            creating: self.creating,
            fields,
            notes: field("notes", "Notes").kind(InputKind::Textarea),
            custom: self.custom_controls.clone(),
            item_ref_suggestions,
            lines,
            company,
            company_filter,
            tabs,
            orders,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Orders {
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
            let (redirect, flash) = self
                .redirect
                .take()
                .map_or((None, None), |(path, message)| {
                    (Some(path), Some((StatusKind::Success, message)))
                });
            let mut query = self.list.to_params();
            if let Some(company) = &self.company_query {
                query.insert("company".into(), company.clone());
            }
            Ok(LiveBody {
                html: self.render()?,
                query,
                rows: self.orders.len(),
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }
}
impl Orders {
    fn capture_order(&mut self, payload: &Value) {
        self.form = crate::custom::capture_form(payload, "order[");
        self.lines.keep_known(&mut self.form);
    }
}

/// The company and supplier a filled currency belongs to, and that currency.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CurrencyFill {
    company_id: i64,
    supplier_id: i64,
    suggested: String,
}

/// `Some` when the form should take `next`. A currency the buyer changed stays
/// put until the company or supplier changes. An empty suggestion changes nothing.
fn fill_order_currency(
    current: &str,
    previous: &CurrencyFill,
    next: &CurrencyFill,
) -> Option<String> {
    let same = previous.company_id == next.company_id && previous.supplier_id == next.supplier_id;
    let still_default =
        current.trim().is_empty() || current.eq_ignore_ascii_case(&previous.suggested);
    if same && !still_default {
        return None;
    }
    let suggested = next.suggested.trim();
    if suggested.is_empty() || current.eq_ignore_ascii_case(suggested) {
        return None;
    }
    Some(suggested.to_owned())
}

#[cfg(test)]
mod currency_fill {
    use super::{fill_order_currency, CurrencyFill};

    fn fill(company: i64, supplier: i64, suggested: &str) -> CurrencyFill {
        CurrencyFill {
            company_id: company,
            supplier_id: supplier,
            suggested: suggested.to_owned(),
        }
    }

    #[test]
    fn a_new_order_takes_the_company_currency() {
        let next = fill(4, 0, "MYR");
        assert_eq!(
            fill_order_currency("", &CurrencyFill::default(), &next).as_deref(),
            Some("MYR")
        );
    }

    #[test]
    fn a_supplier_currency_replaces_the_company_currency() {
        let previous = fill(4, 0, "MYR");
        let next = fill(4, 9, "EUR");
        assert_eq!(
            fill_order_currency("MYR", &previous, &next).as_deref(),
            Some("EUR")
        );
    }

    #[test]
    fn a_supplier_without_one_keeps_the_company_currency() {
        let previous = fill(4, 8, "EUR");
        let next = fill(4, 9, "MYR");
        assert_eq!(
            fill_order_currency("EUR", &previous, &next).as_deref(),
            Some("MYR")
        );
    }

    #[test]
    fn a_changed_currency_stays_until_the_supplier_changes() {
        let previous = fill(4, 9, "EUR");
        assert_eq!(fill_order_currency("USD", &previous, &previous), None);
        let next = fill(4, 10, "JPY");
        assert_eq!(
            fill_order_currency("USD", &previous, &next).as_deref(),
            Some("JPY")
        );
    }
}
