//! Purchase orders list and draft form (Bilimbi `Purchasing.Web.OrdersLive`).
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::{can, id, or_empty, render, text, Core, Flash};
use crate::approvals::TO_APPROVE;
use crate::contributions::ORDERS_PATH;
use crate::{
    ListPage, NewOrder, NewOrderLine, Order, OrderStatus, PriceAgreement, Supplier, TaxCode,
    APPROVE_ORDERS, MANAGE_ORDERS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, Choice, ColumnsOutcome, Combobox, EmptyState, Field, Filter,
    FilterToolbar, FlashMap, FlexRow, Html, InputKind, ListColumns, ListSpec, ListState,
    RecordLink, SortDir, StatusKind, Tab, Tabs, ToolbarControl,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const TABS: [&str; 9] = [
    "all",
    TO_APPROVE,
    "draft",
    "submitted",
    "approved",
    "sent",
    "partially_received",
    "closed",
    "cancelled",
];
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
    lines: Vec<[Field; 6]>,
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
    /// Whether the reader may approve in any company.
    approves: bool,
    creating: bool,
    framed: bool,
    form: HashMap<String, String>,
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
            approves: false,
            creating: false,
            framed,
            form: HashMap::new(),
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
            today: super::today(&bilibi_datetime::DisplayContext::anonymous()),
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
        self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
        let client = db.get().await?;
        self.approves = !crate::approvals::companies(&**client, scope, APPROVE_ORDERS)
            .await?
            .is_empty();
        self.display = self.core.display_context(db, scope).await?;
        self.today = super::today(&self.display);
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
        let current = scope.current_company().map(|id| id.get());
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
        super::or_page(if self.tab() == TO_APPROVE {
            p.browse_orders_to_approve(db, scope, companies, overdue, &browse)
                .await
        } else {
            let status = OrderStatus::parse(self.tab());
            p.browse_orders(db, scope, companies, status, overdue, &browse)
                .await
        })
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
            "save_order" => {
                self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
                if !self.can_manage {
                    self.flash.forbidden("draft purchase orders");
                    return Ok(());
                }
                self.capture_order(payload);
                let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
                let lines = (0..5)
                    .map(|row| {
                        let v = |field: &str| value(&line_name(row, field));
                        NewOrderLine {
                            description: v("description"),
                            external_item_ref: v("external_item_ref"),
                            quantity: v("quantity"),
                            unit: v("unit"),
                            unit_price: v("unit_price"),
                            unit_weight: v("unit_weight"),
                            tax_code_id: params::positive_id(Some(&v("tax_code_id"))),
                            already_billed_quantity: String::new(),
                        }
                    })
                    .filter(|l| !l.description.trim().is_empty())
                    .collect();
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
                match super::calls::submit(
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
                    Err(message) => {
                        self.creating = true;
                        self.flash.error(message);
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
        let today = super::order_prices::utc_today();
        let currency = value("order[currency_code]");
        let has_supplier = self
            .form
            .get("order[supplier_id]")
            .and_then(|raw| raw.parse::<i64>().ok())
            .is_some_and(|id| id > 0 && self.suppliers.iter().any(|s| s.id == id));
        let item_ref_suggestions =
            super::order_prices::item_ref_suggestions(&self.agreements, &currency, &today);
        let lines = (0..5)
            .map(|row| {
                let item_ref = value(&line_name(row, "external_item_ref"));
                let qty = value(&line_name(row, "quantity"));
                let (price_placeholder, price_hint) = super::order_prices::unit_price_guidance(
                    &self.agreements,
                    has_supplier,
                    &currency,
                    &item_ref,
                    &qty,
                    &today,
                );
                [
                    "description",
                    "external_item_ref",
                    "quantity",
                    "unit",
                    "unit_price",
                    "tax_code_id",
                ]
                .map(|name| {
                    let (title, aria) = match name {
                        "description" => ("Description", "description"),
                        "external_item_ref" => ("Item reference", "item reference"),
                        "quantity" => ("Quantity", "quantity"),
                        "unit" => ("Unit", "unit"),
                        "unit_price" => ("Unit price", "unit price"),
                        _ => ("Tax code", "tax code"),
                    };
                    let control = Field::named(line_name(row, name))
                        .id(format!("order_lines_{row}_{name}"))
                        .label(title)
                        .aria_label(format!("Line {} {aria}", row + 1))
                        .value(value(&line_name(row, name)));
                    match name {
                        "external_item_ref" if !item_ref_suggestions.is_empty() => {
                            control.attr("list", "order-item-ref-suggestions")
                        }
                        "quantity" => control.attr("inputmode", "decimal"),
                        "unit_price" => {
                            let control = control
                                .attr("inputmode", "decimal")
                                .hint(price_hint.clone());
                            match &price_placeholder {
                                Some(placeholder) => control.placeholder(placeholder.clone()),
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
                })
            })
            .collect();
        // Only an approver has anything to approve.
        let shown: Vec<&str> = TABS
            .into_iter()
            .filter(|tab| *tab != TO_APPROVE || self.approves || self.tab() == TO_APPROVE)
            .collect();
        let hrefs: Vec<_> = shown
            .iter()
            .map(|t| {
                let mut query = self.list.to_params();
                query.insert("status".into(), (*t).into());
                query.remove("page");
                if let Some(company) = &self.company_query {
                    query.insert("company".into(), company.clone());
                }
                params::address(ORDERS_PATH, &query)
            })
            .collect();
        let ids: Vec<_> = shown.iter().map(|t| format!("order-tab-{t}")).collect();
        let tabs = render(&Tabs {
            id: "order-tabs",
            label: "Order statuses",
            class: "",
            tabs: shown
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
            EmptyState::missing(
                if searching {
                    "No purchase orders match this search."
                } else if self.overdue_only() {
                    "No overdue purchase orders."
                } else if self.tab() == TO_APPROVE {
                    "No purchase orders need your approval."
                } else {
                    "No purchase orders here"
                },
                if searching {
                    "Try a number, a reference or a supplier.".to_owned()
                } else if self.overdue_only() {
                    "Sent and partially received orders past their expected delivery date appear here."
                        .to_owned()
                } else if self.tab() == TO_APPROVE {
                    String::new()
                } else if self.tab() == "all" {
                    "Orders you draft appear here.".to_owned()
                } else {
                    format!("No order is {}.", label(self.tab()).to_lowercase())
                },
            ),
        )?;
        let actions = if self.can_manage {
            super::lists::create_action("open-order", "Purchase order", "open_order")?
        } else {
            Html::EMPTY
        };
        let selected = self.company_query.as_deref().unwrap_or("");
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
fn line_name(row: usize, field: &str) -> String {
    format!("order[lines][{row}][{field}]")
}

impl Orders {
    fn capture_order(&mut self, payload: &Value) {
        self.form = crate::custom::capture_form(payload, "order[");
    }
}
