//! Purchase orders list and draft form (Bilimbi `Purchasing.Web.OrdersLive`).
use super::line_editor::{refusal_text, LineEditor, LineField, LineKind};
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::{can, can_open_approval_rules, capabilities, id, or_empty, render, text, Core, Flash};
use crate::contributions::ORDERS_PATH;
use crate::{
    ListPage, NewOrder, NewOrderLine, Order, OrderStatus, PriceAgreement, Supplier, TaxCode,
    MANAGE_ORDERS,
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

mod tabs;
use tabs::TABS;

/// The New purchase order dialog's line inputs, in the order of its columns and
/// of a pasted row.
static LINES: LineKind = LineKind {
    form: "order",
    noun: "purchase order",
    fields: &[
        LineField {
            name: "description",
            title: "Description",
            aria: "description",
            choice: false,
        },
        LineField {
            name: "external_item_ref",
            title: "Item reference",
            aria: "item reference",
            choice: false,
        },
        LineField {
            name: "quantity",
            title: "Quantity",
            aria: "quantity",
            choice: false,
        },
        LineField {
            name: "unit",
            title: "Unit",
            aria: "unit",
            choice: false,
        },
        LineField {
            name: "unit_price",
            title: "Unit price",
            aria: "unit price",
            choice: false,
        },
        LineField {
            name: "tax_code_id",
            title: "Tax code",
            aria: "tax code",
            choice: true,
        },
    ],
    add_event: "add_order_line",
    remove_event: "remove_order_line",
    paste_event: "paste_order_lines",
};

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
    fields: Vec<Field>,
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
    creating: bool,
    framed: bool,
    form: HashMap<String, String>,
    lines: LineEditor,
    definitions: Vec<bilibi_custom_fields::Definition>,
    custom_controls: Vec<Html>,
    orders: Vec<Order>,
    total: i64,
    companies: Vec<super::CompanyName>,
    /// `None` when the request did not name `company`. `Some("")` lists every
    /// allowed company. Never stores company 0.
    company_query: Option<String>,
    company_search: String,
    suppliers: Vec<Supplier>,
    taxes: Vec<TaxCode>,
    agreements: Vec<PriceAgreement>,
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
                        ("expected", "Expected"),
                        ("status", "Status"),
                    ],
                    &["total"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            can_manage: false,
            can_manage_rules: false,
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
        self.columns.load(&self.orders, |o| o.id.to_string());
        Ok(())
    }
    async fn page(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        companies: &[i64],
    ) -> Result<ListPage<Order>> {
        let p = &self.core.purchasing;
        let overdue = self.overdue_only().then_some(self.today);
        let browse = browse_of(&self.list);
        let status = OrderStatus::parse(self.tab());
        super::or_page(
            p.browse_orders(db, scope, companies, status, overdue, &browse)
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
                    _ => {
                        let taxes = &self.taxes;
                        self.lines
                            .paste(&mut self.form, |_, code, row| {
                                taxes
                                    .iter()
                                    .find(|tax| tax.code.eq_ignore_ascii_case(code))
                                    .map(|tax| tax.id.to_string())
                                    .ok_or_else(|| {
                                        format!(
                                            "Tax code {code} on pasted row {row} is not active for this company, so nothing was added. Change or clear that code, or check the active tax codes in Suppliers."
                                        )
                                    })
                            })
                            .err()
                    }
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
                let lines = self.lines.take(&self.form, |v| NewOrderLine {
                    description: v("description"),
                    external_item_ref: v("external_item_ref"),
                    quantity: v("quantity"),
                    unit: v("unit"),
                    unit_price: v("unit_price"),
                    unit_weight: v("unit_weight"),
                    tax_code_id: params::positive_id(Some(&v("tax_code_id"))),
                    already_billed_quantity: String::new(),
                });
                let input = NewOrder {
                    supplier_id: id(payload, "order[supplier_id]"),
                    currency_code: value("order[currency_code]"),
                    reference: value("order[reference]"),
                    notes: value("order[notes]"),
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
        let mut supplier_field = field("supplier_id", "Supplier")
            .required()
            .kind(InputKind::Select)
            .prompt("Choose a supplier")
            .options(
                self.suppliers
                    .iter()
                    .map(|s| Choice::new(&s.name, s.id.to_string()))
                    .collect(),
            );
        if self.suppliers.is_empty() {
            supplier_field =
                supplier_field.hint("No active supplier yet, so add one in Suppliers.");
        }
        let fields = vec![
            supplier_field,
            field("currency_code", "Currency")
                .required()
                .attr("maxlength", "3")
                .hint("Three letters, fixed once the order leaves draft."),
            field("reference", "Supplier reference"),
            field("expected_on", "Expected delivery").kind(InputKind::Date),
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
        let guide = LineGuide {
            item_ref_suggestions: &item_ref_suggestions,
            currency: &currency,
            today: &today,
            has_supplier,
        };
        let lines = self.lines.view(&self.form, |field, row, control| {
            self.refine_line(field, row, control, &guide)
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
            .map(|o| {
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
                super::lists::with_expected(row, &self.display, o, self.today)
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
                        "Sent and partially received orders past their expected delivery date appear here."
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
/// What the page knows that a line's inputs depend on.
#[derive(Clone, Copy)]
struct LineGuide<'a> {
    item_ref_suggestions: &'a [String],
    currency: &'a str,
    today: &'a str,
    has_supplier: bool,
}

impl Orders {
    /// What an order line's input has beyond the plain control: the item
    /// reference suggestions, the price hint taken from the supplier's
    /// agreements for that row's item and quantity, and the tax code choices.
    fn refine_line(&self, field: &LineField, row: u32, control: Field, guide: &LineGuide) -> Field {
        let LineGuide {
            item_ref_suggestions,
            currency,
            today,
            has_supplier,
        } = *guide;
        match field.name {
            "external_item_ref" if !item_ref_suggestions.is_empty() => {
                control.attr("list", "order-item-ref-suggestions")
            }
            "quantity" => control.attr("inputmode", "decimal"),
            "unit_price" => {
                let (placeholder, hint) = super::order_prices::unit_price_guidance(
                    &self.agreements,
                    has_supplier,
                    currency,
                    &self.lines.value(&self.form, row, "external_item_ref"),
                    &self.lines.value(&self.form, row, "quantity"),
                    today,
                );
                let control = control.attr("inputmode", "decimal").hint(hint);
                match placeholder {
                    Some(placeholder) => control.placeholder(placeholder),
                    None => control,
                }
            }
            "tax_code_id" => control.kind(InputKind::Select).prompt("None").options(
                self.taxes
                    .iter()
                    .map(|t| Choice::new(&t.code, t.id.to_string()))
                    .collect(),
            ),
            _ => control,
        }
    }

    fn capture_order(&mut self, payload: &Value) {
        self.form = crate::custom::capture_form(payload, "order[");
        self.lines.keep_known(&mut self.form);
    }
}
