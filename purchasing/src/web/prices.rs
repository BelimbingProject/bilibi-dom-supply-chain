//! `/supply-chain/price-agreements`: effective-dated unit prices by supplier,
//! item, currency and quantity tier (minimum and optional exclusive maximum).
//! Viewing needs `supply-chain.purchasing.view`. Adding and the active switch
//! need `supply-chain.purchasing.configuration.manage`, read again on every
//! write.
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::{can, id, or_empty, render, text, Core, Flash};
use crate::{PriceAgreement, Supplier, CONFIGURE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ColumnsOutcome, EmptyState, Field, FlashMap, FlexRow, Html, InputKind, ListColumns,
    ListSpec, ListState, SortDir, Toggle,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const DENIED: &str = "You do not have permission to configure purchasing.";
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    with_pages(ListSpec {
        sortable: [
            "company", "supplier", "item", "currency", "minimum", "maximum", "price", "from",
            "until", "state",
        ]
        .into_iter()
        .map(|column| (column.to_owned(), SortDir::Asc))
        .collect::<BTreeMap<_, _>>(),
        default_sort: Some("supplier".into()),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    })
    .shared()
    .expect("price agreement list spec")
});

#[derive(Template)]
#[template(path = "prices.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    fields: Vec<Field>,
    active: Field,
    company: Html,
    company_filter: Html,
    agreements: Html,
}

pub(super) struct Prices {
    core: Arc<Core>,
    can_configure: bool,
    creating: bool,
    form: HashMap<String, String>,
    agreements: Vec<PriceAgreement>,
    total: i64,
    suppliers: Vec<Supplier>,
    companies: Vec<super::CompanyName>,
    company_query: Option<String>,
    company_search: String,
    list: ListState,
    columns: ListColumns,
    rows_changed: bool,
    display: bilibi_datetime::DisplayContext,
    flash: Flash,
}

impl Prices {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            core,
            can_configure: false,
            creating: false,
            form: HashMap::new(),
            agreements: Vec::new(),
            total: 0,
            suppliers: Vec::new(),
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            columns: ListColumns::mount(
                "price-agreements-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("supplier", "Supplier"),
                        ("item", "Item"),
                        ("currency", "Currency"),
                        ("minimum", "Minimum"),
                        ("maximum", "Below quantity"),
                        ("price", "Unit price"),
                        ("from", "From"),
                        ("until", "Until"),
                        ("state", "Active"),
                    ],
                    &["minimum", "maximum", "price"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            display: bilibi_datetime::DisplayContext::anonymous(),
            flash: Flash::default(),
        })
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.can_configure = can(db, &self.core, scope, CONFIGURE).await?;
        self.display = self.core.display_context(db, scope).await?;
        let purchasing = &self.core.purchasing;
        let reached = super::reach(
            purchasing,
            db,
            scope,
            crate::VIEW,
            self.company_query.is_some(),
            self.company_query.as_deref().unwrap_or(""),
        )
        .await?;
        self.company_query = Some(
            reached
                .selected
                .map(|id| id.to_string())
                .unwrap_or_default(),
        );
        let listed = super::listed_ids(&reached);
        self.companies = reached.companies;
        if self.creating {
            super::ensure_form_company(
                &mut self.form,
                "agreement[company_id]",
                &self.companies,
                scope.current_company().map(|id| id.get()),
            );
            if let Some(company) = super::chosen_company(
                &self.companies,
                self.form.get("agreement[company_id]").map(String::as_str),
            ) {
                if !self
                    .suppliers
                    .iter()
                    .any(|supplier| supplier.company_id == company)
                {
                    let extra =
                        or_empty(purchasing.list_suppliers(db, scope, company, false).await)?;
                    self.suppliers.extend(extra);
                }
            }
        }
        if !self.rows_changed {
            return Ok(());
        }
        let mut page = super::or_page(
            purchasing
                .browse_price_agreements(db, scope, &listed, &browse_of(&self.list))
                .await,
        )?;
        if realign(&mut self.list, page.total) {
            page = super::or_page(
                purchasing
                    .browse_price_agreements(db, scope, &listed, &browse_of(&self.list))
                    .await,
            )?;
        }
        self.total = page.total;
        self.agreements = page.rows;
        self.suppliers = or_empty(
            purchasing
                .list_suppliers_in(db, scope, &listed, false)
                .await,
        )?;
        self.columns
            .load(&self.agreements, |agreement| agreement.id.to_string());
        Ok(())
    }

    fn supplier_name(&self, supplier_id: i64) -> String {
        self.suppliers
            .iter()
            .find(|supplier| supplier.id == supplier_id)
            .map(|supplier| supplier.name.clone())
            .unwrap_or_else(|| format!("Supplier {supplier_id}"))
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "agreements_grid" => {
                self.rows_changed = false;
                if let ColumnsOutcome::Sort(column) = self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                ) {
                    if !self.list.next_sort(&column) {
                        return Err(Error::Invalid);
                    }
                    self.rows_changed = true;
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
                    .map_err(Error::refused)?;
                if let Some(value) = posted.get("company") {
                    self.company_query = Some(value.clone());
                }
                if let Some(value) = posted.get("company_search") {
                    self.company_search = value.clone();
                }
                self.list.apply_filters(&posted);
            }
            "agreement_form" => {
                self.rows_changed = false;
                let previous = self.form.get("agreement[company_id]").cloned();
                self.form = form_fields(payload);
                if previous.as_deref() != self.form.get("agreement[company_id]").map(String::as_str)
                {
                    self.form.remove("agreement[supplier_id]");
                }
            }
            "open_agreement" | "close_agreement" => {
                self.can_configure = can(db, &self.core, scope, CONFIGURE).await?;
                self.rows_changed = false;
                if !self.can_configure {
                    self.creating = false;
                    self.flash.error(DENIED);
                } else {
                    self.creating = text(payload, "type") == "open_agreement";
                }
            }
            "save_agreement" | "toggle_agreement" => {
                self.can_configure = can(db, &self.core, scope, CONFIGURE).await?;
                if !self.can_configure {
                    self.flash.error(DENIED);
                    return Ok(());
                }
                if text(payload, "type") == "save_agreement" {
                    self.save(db, scope, credential, payload).await?;
                } else {
                    self.toggle(db, scope, credential, payload).await?;
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        self.form = form_fields(payload);
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let company = super::chosen_company(
            &self.companies,
            self.form.get("agreement[company_id]").map(String::as_str),
        );
        let Some(company) = company else {
            self.creating = true;
            super::missing_company(&mut self.flash);
            return Ok(());
        };
        let mut body = json!({
            "company_id": company,
            "external_item_ref": value("agreement[external_item_ref]"),
            "currency_code": value("agreement[currency_code]"),
            "min_quantity": value("agreement[min_quantity]"),
            "max_quantity": value("agreement[max_quantity]"),
            "unit_price": value("agreement[unit_price]"),
            "effective_on": value("agreement[effective_on]"),
            "effective_until": value("agreement[effective_until]"),
            "active": value("agreement[active]") != "false",
        });
        if let Some(supplier_id) = id(payload, "agreement[supplier_id]") {
            body["supplier_id"] = json!(supplier_id);
        }
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "save_agreement",
            crate::agent_contracts::PRICE_SAVE,
            body,
        )
        .await?
        {
            Ok(saved) => {
                let item = saved.text("external_item_ref")?.to_owned();
                self.form.clear();
                self.creating = false;
                self.flash
                    .success(format!("Price agreement for {item} saved."));
            }
            Err(message) => {
                self.creating = true;
                self.flash.error(message);
            }
        }
        Ok(())
    }

    async fn toggle(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let Some(agreement_id) = id(payload, "id") else {
            self.flash
                .error("That price agreement is no longer available.");
            return Ok(());
        };
        let active = self
            .agreements
            .iter()
            .find(|agreement| agreement.id == agreement_id)
            .map(|agreement| agreement.active);
        let Some(active) = active else {
            self.flash
                .error("That price agreement is no longer available.");
            return Ok(());
        };
        let Some(company) = self
            .agreements
            .iter()
            .find(|agreement| agreement.id == agreement_id)
            .map(|agreement| agreement.company_id)
            .filter(|company| *company > 0)
        else {
            self.flash
                .error("That price agreement is no longer available.");
            return Ok(());
        };
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "toggle_agreement",
            crate::agent_contracts::PRICE_SAVE,
            json!({
                "company_id": company,
                "price_agreement_id": agreement_id,
                "active": !active,
            }),
        )
        .await?
        {
            Ok(_) => self.flash.success(if active {
                String::from("Price agreement turned off.")
            } else {
                String::from("Price agreement turned on.")
            }),
            Err(message) => self.flash.error(message),
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let field = |name: &str, title: &str| {
            Field::in_form("agreement", name)
                .label(title)
                .value(value(&format!("agreement[{name}]")))
        };
        let form_company = value("agreement[company_id]")
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0);
        let company = super::company_combobox(
            "agreement-company",
            "agreement[company_id]",
            &self.companies,
            &value("agreement[company_id]"),
        )?;
        let company_filter = super::list_toolbar(
            "agreement-filters",
            "agreement-search",
            "Search price agreements",
            "Supplier or item",
            &self.list,
            &self.companies,
            self.company_query.as_deref().unwrap_or(""),
            &self.company_search,
        )?;
        let fields = vec![
            field("supplier_id", "Supplier")
                .required()
                .kind(InputKind::Select)
                .prompt("Choose a supplier")
                .options(
                    self.suppliers
                        .iter()
                        .filter(|supplier| {
                            supplier.active
                                && form_company.is_none_or(|company| supplier.company_id == company)
                        })
                        .map(|supplier| {
                            bilibi_ui::Choice::new(&supplier.name, supplier.id.to_string())
                        })
                        .collect(),
                ),
            field("external_item_ref", "Item reference")
                .required()
                .hint("The same reference a purchase order line uses."),
            field("currency_code", "Currency")
                .required()
                .attr("maxlength", "3")
                .hint("Three letters, the same as the purchase order."),
            field("min_quantity", "Minimum quantity")
                .required()
                .attr("inputmode", "decimal")
                .hint("Applies at or above this ordered quantity, or use 0 for any quantity."),
            field("max_quantity", "Below quantity").attr("inputmode", "decimal"),
            field("unit_price", "Unit price")
                .required()
                .attr("inputmode", "decimal"),
            field("effective_on", "Effective from")
                .required()
                .kind(InputKind::Date),
            field("effective_until", "Effective until")
                .kind(InputKind::Date)
                .hint("Leave blank to keep open."),
        ];
        let active = field("active", "Active")
            .kind(InputKind::Switch)
            .value(if value("agreement[active]") == "false" {
                String::from("false")
            } else {
                String::from("true")
            })
            .hint("Off agreements are kept and are not used on new lines.");
        let rows = self
            .agreements
            .iter()
            .map(|agreement| {
                let id_text = agreement.id.to_string();
                let state = if self.can_configure {
                    render(&Toggle {
                        on: agreement.active,
                        label: "Active",
                        id: &format!("price-active-{}", agreement.id),
                        event: "toggle_agreement",
                        name: "id",
                        value: &id_text,
                        disabled: false,
                    })?
                } else {
                    Html::text(if agreement.active { "On" } else { "Off" })
                };
                Ok(FlexRow::new(id_text)
                    .slot(
                        "company",
                        Html::text(&super::company_name(&self.companies, agreement.company_id)),
                    )
                    .slot(
                        "supplier",
                        Html::text(&self.supplier_name(agreement.supplier_id)),
                    )
                    .slot("item", Html::text(&agreement.external_item_ref))
                    .slot("currency", Html::text(&agreement.currency_code))
                    .slot(
                        "minimum",
                        Html::text(&super::format_qty(agreement.min_quantity)),
                    )
                    .slot(
                        "maximum",
                        agreement
                            .max_quantity
                            .map(|quantity| Html::text(&super::format_qty(quantity)))
                            .unwrap_or(Html::EMPTY),
                    )
                    .slot(
                        "price",
                        Html::text(&super::format_price(agreement.unit_price)),
                    )
                    .cell(
                        "from",
                        super::date_cell(&self.display, Some(agreement.effective_on.as_str())),
                    )
                    .cell(
                        "until",
                        super::date_cell(&self.display, agreement.effective_until.as_deref()),
                    )
                    .slot("state", state))
            })
            .collect::<Result<Vec<_>>>()?;
        let searching = !self.list.search.trim().is_empty();
        let agreements = paged_table(
            "price-agreements-table",
            "Price agreements",
            "agreements_grid",
            &self.columns,
            &self.list,
            rows,
            false,
            &["item", "supplier", "price", "until"],
            self.total,
            EmptyState::missing(
                if searching {
                    "No price agreements match this search."
                } else {
                    "No price agreements yet"
                },
                if searching {
                    "Try a supplier or an item reference.".into()
                } else {
                    "Add the unit price a supplier charges for an item.".into()
                },
            ),
        )?;
        let actions = if self.can_configure {
            super::lists::create_action("open-agreement", "price agreement", "open_agreement")?
        } else {
            Html::EMPTY
        };
        View {
            flash: self.flash.map(),
            actions,
            creating: self.creating,
            fields,
            active,
            company,
            company_filter,
            agreements,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

fn form_fields(payload: &Value) -> HashMap<String, String> {
    payload
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.starts_with("agreement["))
        .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned())))
        .take(32)
        .collect()
}

impl LiveState<Scope, Error> for Prices {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(query) => {
                    self.company_query = query.get("company").cloned();
                    self.list =
                        ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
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
                rows: self.agreements.len(),
                ..LiveBody::default()
            })
        })
    }
}
