//! `/supply-chain/suppliers` (Bilimbi `Purchasing.Web.SuppliersLive`): the
//! company's suppliers and tax codes, each in a FlexTable, with the add
//! forms, the Deactivate/Activate toggle and Link vendor on a supplier with
//! no Core party. Viewing needs
//! `supply-chain.purchasing.view`. Each event and its shared operation
//! recheck suppliers.manage for suppliers or configuration.manage for tax.
//!
//! A toggle names its row and the state its label promises, as Bilimbi's
//! button carries `active={not active}`, and the page sends the opposite as
//! `expected_active`, so a page drawn before someone else's change cannot
//! undo it: the write is refused as already done.
use super::lists::{browse_of, columns, paged_table_events, realign, with_pages, TwoLineCell};
use super::{can, capabilities, form_values, id, or_empty, or_page, render, Core, Flash};
use crate::suppliers::SharedParty;
use crate::vendor_rights::Adding;
use crate::{validate::field_message, Supplier, TaxCode, CONFIGURE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, Choice, ColumnsOutcome, EmptyState, Field, FlashMap, FlexRow, Html, InputKind,
    ListColumns, ListSpec, ListState, RowMode, SortDir,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const SUPPLIER_FIELDS: [&str; 12] = [
    "code",
    "name",
    "contact_name",
    "email",
    "phone",
    "address_line1",
    "address_line2",
    "address_line3",
    "locality",
    "postcode",
    "country_iso",
    "admin1_code",
];
const TAX_CODE_FIELDS: [&str; 3] = ["code", "name", "rate"];

/// Sorting and paging on the columns Bilimbi shows, in the database; the tax
/// codes' names carry a `tax_` prefix so both lists share one address. The
/// facade's order (by code) is the default and leaves the address bare.
pub(super) fn spec(prefix: &str, columns: &[&str]) -> Arc<ListSpec> {
    with_pages(ListSpec {
        sortable: columns
            .iter()
            .map(|column| ((*column).to_owned(), SortDir::Asc))
            .collect::<BTreeMap<_, _>>(),
        default_sort: Some("code".into()),
        param_prefix: prefix.into(),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    })
    .shared()
    .expect("purchasing list spec")
}
static SUPPLIERS: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    spec(
        "",
        &["company", "code", "name", "contact", "location", "state"],
    )
});
static TAX_CODES: LazyLock<Arc<ListSpec>> =
    LazyLock::new(|| spec("tax_", &["company", "code", "name", "rate", "state"]));

#[derive(Template)]
#[template(path = "suppliers.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    supplier_open: bool,
    tax_open: bool,
    supplier_fields: Vec<Field>,
    tax_code_fields: Vec<Field>,
    supplier_company: Html,
    tax_company: Html,
    company_filter: Html,
    link: Option<LinkForm<'a>>,
    suppliers: Html,
    tax_codes: Html,
}

struct LinkForm<'a> {
    supplier: &'a str,
    party: Option<Field>,
}

pub(super) struct Suppliers {
    core: Arc<Core>,
    can_manage_suppliers: bool,
    can_configure: bool,
    supplier_open: bool,
    tax_open: bool,
    supplier_form: HashMap<String, String>,
    supplier_errors: BTreeMap<String, Vec<String>>,
    tax_code_form: HashMap<String, String>,
    suppliers: Vec<Supplier>,
    suppliers_total: i64,
    shared: Vec<SharedParty>,
    linking: Option<i64>,
    candidates: Vec<SharedParty>,
    tax_codes: Vec<TaxCode>,
    tax_codes_total: i64,
    companies: Vec<super::CompanyName>,
    company_query: Option<String>,
    company_search: String,
    supplier_list: ListState,
    tax_code_list: ListState,
    supplier_columns: ListColumns,
    tax_code_columns: ListColumns,
    /// Whether this update needs fresh supplier and tax code rows.
    rows_changed: bool,
    flash: Flash,
}

fn parse(query: &HashMap<String, String>, spec: &Arc<ListSpec>) -> Result<ListState> {
    ListState::parse(query, spec.clone()).map_err(|_| Error::Internal)
}

impl Suppliers {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        let supplier_columns = ListColumns::mount(
            "suppliers-table",
            columns(
                &[
                    ("company", "Company"),
                    ("code", "Code"),
                    ("name", "Name"),
                    ("contact", "Contact"),
                    ("location", "Location"),
                    ("state", "State"),
                ],
                &[],
            ),
        )
        .map_err(|_| Error::Internal)?;
        let tax_code_columns = ListColumns::mount(
            "tax-codes-table",
            columns(
                &[
                    ("company", "Company"),
                    ("code", "Code"),
                    ("name", "Name"),
                    ("rate", "Rate (%)"),
                    ("state", "State"),
                ],
                &["rate"],
            ),
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            core,
            can_manage_suppliers: false,
            can_configure: false,
            supplier_open: false,
            tax_open: false,
            supplier_form: HashMap::new(),
            supplier_errors: BTreeMap::new(),
            tax_code_form: HashMap::new(),
            suppliers: Vec::new(),
            suppliers_total: 0,
            shared: Vec::new(),
            linking: None,
            candidates: Vec::new(),
            tax_codes: Vec::new(),
            tax_codes_total: 0,
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            supplier_list: parse(query, &SUPPLIERS)?,
            tax_code_list: parse(query, &TAX_CODES)?,
            supplier_columns,
            tax_code_columns,
            rows_changed: true,
            flash: Flash::default(),
        })
    }

    fn query(&self) -> HashMap<String, String> {
        let mut query = self.supplier_list.to_params();
        query.extend(self.tax_code_list.to_params());
        if let Some(company) = &self.company_query {
            query.insert("company".into(), company.clone());
        }
        query
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let grants = super::capabilities(db, scope).await?;
        self.can_configure = grants.contains(CONFIGURE);
        self.can_manage_suppliers = grants.contains(crate::MANAGE_SUPPLIERS);
        self.supplier_open &= self.can_manage_suppliers && Adding::Supplier.allowed(&grants);
        self.tax_open &= self.can_configure;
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
        let current = scope.current_company().map(|id| id.get());
        for (open, form) in [
            (self.supplier_open, &mut self.supplier_form),
            (self.tax_open, &mut self.tax_code_form),
        ] {
            if open {
                super::ensure_form_company(form, "company_id", &self.companies, current);
            }
        }
        if self.rows_changed {
            let browse = browse_of(&self.supplier_list);
            let mut page = or_page(
                purchasing
                    .browse_suppliers(db, scope, &listed, &browse)
                    .await,
            )?;
            if realign(&mut self.supplier_list, page.total) {
                let browse = browse_of(&self.supplier_list);
                page = or_page(
                    purchasing
                        .browse_suppliers(db, scope, &listed, &browse)
                        .await,
                )?;
            }
            self.suppliers_total = page.total;
            self.suppliers = page.rows;
            let browse = browse_of(&self.tax_code_list);
            let mut page = or_page(
                purchasing
                    .browse_tax_codes(db, scope, &listed, &browse)
                    .await,
            )?;
            if realign(&mut self.tax_code_list, page.total) {
                let browse = browse_of(&self.tax_code_list);
                page = or_page(
                    purchasing
                        .browse_tax_codes(db, scope, &listed, &browse)
                        .await,
                )?;
            }
            self.tax_codes_total = page.total;
            self.tax_codes = page.rows;
        }
        self.shared = match super::chosen_company(
            &self.companies,
            self.supplier_form.get("company_id").map(String::as_str),
        ) {
            Some(company) if self.supplier_open => {
                let mut parties =
                    or_empty(purchasing.list_vendor_parties(db, scope, company).await)?;
                parties.retain(|party| party.holder.is_none());
                parties
            }
            _ => Vec::new(),
        };
        let linking = self
            .linking_supplier()
            .filter(|_| self.can_manage_suppliers)
            .map(|supplier| (supplier.id, supplier.company_id));
        self.linking = linking.map(|(id, _)| id);
        self.candidates = match linking {
            Some((_, company)) => {
                or_empty(purchasing.list_vendor_parties(db, scope, company).await)?
            }
            None => Vec::new(),
        };
        Ok(())
    }

    fn linking_supplier(&self) -> Option<&Supplier> {
        self.suppliers
            .iter()
            .find(|supplier| Some(supplier.id) == self.linking && supplier.party_id.is_none())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let kind = payload
            .get("type")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        let key = if kind.ends_with("tax_code") {
            CONFIGURE
        } else {
            crate::MANAGE_SUPPLIERS
        };
        match kind {
            "suppliers_grid" => {
                let outcome = self.supplier_columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                self.columns_outcome(outcome, false)?;
            }
            "tax_codes_grid" => {
                let outcome = self.tax_code_columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                self.columns_outcome(outcome, true)?;
            }
            "clear-flash" => {
                self.flash.clear(payload.get("key").and_then(Value::as_str));
                self.rows_changed = false;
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
            }
            "suppliers_page" => {
                self.supplier_list
                    .put_page(payload.get("page").and_then(Value::as_str));
            }
            "tax_codes_page" => {
                self.tax_code_list
                    .put_page(payload.get("page").and_then(Value::as_str));
            }
            "suppliers_filters" => {
                let posted = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                self.supplier_list.apply_filters(&posted);
            }
            "tax_codes_filters" => {
                let posted = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                self.tax_code_list.apply_filters(&posted);
            }
            "close_link" => {
                self.linking = None;
                self.rows_changed = false;
            }
            "open_supplier" | "close_supplier" | "open_tax_code" | "close_tax_code"
            | "open_link" => {
                self.rows_changed = false;
                self.supplier_open = false;
                self.tax_open = false;
                let granted = capabilities(db, scope).await?;
                if !granted.contains(key) {
                    self.linking = None;
                    self.flash.forbidden("configure purchasing");
                } else if kind == "open_supplier" && !Adding::Supplier.allowed(&granted) {
                    self.linking = None;
                    self.flash.error(Adding::Supplier.sentence());
                } else {
                    self.supplier_open = kind == "open_supplier";
                    self.tax_open = kind == "open_tax_code";
                    if kind == "open_link" {
                        self.linking = id(payload, "id");
                    }
                }
            }
            "save_supplier" | "toggle_supplier" | "save_link" | "save_tax_code"
            | "toggle_tax_code" => {
                if can(db, scope, key).await? {
                    self.write(db, scope, credential, kind, payload).await?;
                } else {
                    self.flash.forbidden("configure purchasing");
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    /// A column operation changes only what is on screen; a sort reads the
    /// page again in its new order.
    fn columns_outcome(&mut self, outcome: ColumnsOutcome, tax_codes: bool) -> Result<()> {
        self.rows_changed = false;
        if let ColumnsOutcome::Sort(column) = outcome {
            let list = if tax_codes {
                &mut self.tax_code_list
            } else {
                &mut self.supplier_list
            };
            if !list.next_sort(&column) {
                return Err(Error::Invalid);
            }
            self.rows_changed = true;
        }
        Ok(())
    }

    /// Companies to try for a row raised by a control that may no longer be
    /// on the current page, with the filtered company first.
    fn lookup_companies(&self) -> Vec<i64> {
        let mut ids = Vec::with_capacity(self.companies.len() + 1);
        if let Some(selected) = self
            .company_query
            .as_deref()
            .and_then(|raw| raw.parse::<i64>().ok())
            .filter(|id| *id > 0)
        {
            ids.push(selected);
        }
        for company in &self.companies {
            if !ids.contains(&company.id) {
                ids.push(company.id);
            }
        }
        ids
    }

    async fn supplier_by_id(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        supplier_id: i64,
    ) -> Result<Option<Supplier>> {
        if let Some(supplier) = self
            .suppliers
            .iter()
            .find(|supplier| supplier.id == supplier_id)
        {
            return Ok(Some(supplier.clone()));
        }
        for company in self.lookup_companies() {
            match self
                .core
                .purchasing
                .get_supplier(db, scope, company, supplier_id)
                .await
            {
                Ok(Some(supplier)) => return Ok(Some(supplier)),
                Ok(None) | Err(Error::Forbidden | Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    async fn tax_code_by_id(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        tax_code_id: i64,
    ) -> Result<Option<TaxCode>> {
        if let Some(tax_code) = self
            .tax_codes
            .iter()
            .find(|tax_code| tax_code.id == tax_code_id)
        {
            return Ok(Some(tax_code.clone()));
        }
        for company in self.lookup_companies() {
            match self
                .core
                .purchasing
                .get_tax_code(db, scope, company, tax_code_id)
                .await
            {
                Ok(Some(tax_code)) => return Ok(Some(tax_code)),
                Ok(None) | Err(Error::Forbidden | Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    async fn write(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        macro_rules! run {
            ($contract:expr, $input:expr $(,)?) => {
                super::calls::submit(db, &self.core, scope, credential, kind, $contract, $input)
            };
        }
        match kind {
            "save_supplier" => {
                let form = form_values(payload, "supplier", &SUPPLIER_FIELDS);
                let company = super::chosen_company(
                    &self.companies,
                    payload.get("supplier[company_id]").and_then(Value::as_str),
                );
                let Some(company) = company else {
                    self.supplier_form = form;
                    self.supplier_open = true;
                    super::missing_company(&mut self.flash);
                    return Ok(());
                };
                match super::calls::submit_fields(
                    db,
                    &self.core,
                    scope,
                    credential,
                    kind,
                    crate::agent_operations::suppliers::CREATE,
                    super::calls::fields(company, &form),
                )
                .await?
                {
                    Ok(saved) => {
                        self.supplier_form.clear();
                        self.supplier_errors.clear();
                        self.supplier_open = false;
                        self.rows_changed = true;
                        self.flash
                            .success(format!("Supplier {} added.", saved.text("code")?));
                    }
                    Err(fields) => {
                        self.supplier_form = form;
                        self.supplier_open = true;
                        if let Some(messages) = fields.get("record") {
                            self.flash.error(messages.join(" "));
                        }
                        self.supplier_errors = fields;
                    }
                }
            }
            "save_tax_code" => {
                let form = form_values(payload, "tax_code", &TAX_CODE_FIELDS);
                let company = super::chosen_company(
                    &self.companies,
                    payload.get("tax_code[company_id]").and_then(Value::as_str),
                );
                let Some(company) = company else {
                    self.tax_code_form = form;
                    self.tax_open = true;
                    super::missing_company(&mut self.flash);
                    return Ok(());
                };
                match run!(
                    crate::agent_operations::suppliers::TAX_CREATE,
                    super::calls::fields(company, &form),
                )
                .await?
                {
                    Ok(saved) => {
                        self.tax_code_form.clear();
                        self.tax_open = false;
                        self.flash
                            .success(format!("Tax code {} added.", saved.text("code")?));
                    }
                    Err(message) => {
                        self.tax_code_form = form;
                        self.tax_open = true;
                        self.flash.error(message);
                    }
                }
            }
            "toggle_supplier" => {
                let shown = match id(payload, "id") {
                    Some(supplier_id) => self.supplier_by_id(db, scope, supplier_id).await?,
                    None => None,
                };
                let Some(shown) = shown else {
                    self.flash.error("That supplier is no longer available.");
                    return Ok(());
                };
                let active = wanted(payload)?;
                let mut input =
                    super::calls::flagged(shown.company_id, "supplier_id", shown.id, active);
                input["expected_active"] = Value::Bool(!active);
                match run!(crate::agent_operations::suppliers::UPDATE, input).await? {
                    Ok(saved) => self.flash.success(format!(
                        "Supplier {} is now {}.",
                        saved.text("code")?,
                        state(saved.flag("active")?)
                    )),
                    Err(message) => self.flash.error(message),
                }
            }
            "save_link" => {
                let Some(shown) = self.linking_supplier() else {
                    self.flash.error("That supplier is no longer available.");
                    return Ok(());
                };
                let (company, supplier) = (shown.company_id, shown.id);
                let Some((kind, party)) = payload
                    .get("link[party]")
                    .and_then(Value::as_str)
                    .and_then(|value| value.split_once(':'))
                    .and_then(|(kind, id)| Some((kind, id.parse::<i64>().ok()?)))
                else {
                    self.flash.error("Choose the Core vendor.");
                    return Ok(());
                };
                match run!(
                    crate::agent_operations::suppliers::UPDATE,
                    serde_json::json!({
                        "company_id": company, "supplier_id": supplier,
                        "party_kind": kind, "party_id": party,
                    }),
                )
                .await?
                {
                    Ok(saved) => {
                        self.linking = None;
                        self.flash.success(format!(
                            "Supplier {} is now linked to its Core vendor.",
                            saved.text("code")?
                        ));
                    }
                    Err(message) => self.flash.error(message),
                }
            }
            "toggle_tax_code" => {
                let shown = match id(payload, "id") {
                    Some(tax_code_id) => self.tax_code_by_id(db, scope, tax_code_id).await?,
                    None => None,
                };
                let Some(shown) = shown else {
                    self.flash.error("That tax code is no longer available.");
                    return Ok(());
                };
                let active = wanted(payload)?;
                let mut input =
                    super::calls::flagged(shown.company_id, "tax_code_id", shown.id, active);
                input["expected_active"] = Value::Bool(!active);
                match run!(crate::agent_operations::suppliers::TAX_UPDATE, input).await? {
                    Ok(saved) => self.flash.success(format!(
                        "Tax code {} is now {}.",
                        saved.text("code")?,
                        state(saved.flag("active")?)
                    )),
                    Err(message) => self.flash.error(message),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let supplier_fields = supplier_fields(&self.supplier_form, &self.supplier_errors);
        let tax_code_fields = tax_code_fields(&self.tax_code_form);
        let supplier_company = super::company_combobox(
            "supplier-company",
            "supplier[company_id]",
            &self.companies,
            self.supplier_form
                .get("company_id")
                .map(String::as_str)
                .unwrap_or(""),
        )?;
        let tax_company = super::company_combobox(
            "tax-code-company",
            "tax_code[company_id]",
            &self.companies,
            self.tax_code_form
                .get("company_id")
                .map(String::as_str)
                .unwrap_or(""),
        )?;
        let company_filter = super::company_filter(
            "supplier-company-filter",
            &self.companies,
            self.company_query.as_deref().unwrap_or(""),
            &self.company_search,
        )?;
        let mut actions = Html::EMPTY;
        if self.can_manage_suppliers {
            actions.push(&super::lists::create_action(
                "open-supplier",
                "Supplier",
                "open_supplier",
            )?);
        }
        if self.can_configure {
            actions.push(&super::lists::create_action(
                "open-tax-code",
                "Tax code",
                "open_tax_code",
            )?);
        }
        let link = self.linking_supplier().map(|supplier| LinkForm {
            supplier: &supplier.name,
            party: (!self.candidates.is_empty()).then(|| {
                Field::in_form("link", "party")
                    .label("Core vendor")
                    .kind(InputKind::Select)
                    .prompt("Choose")
                    .options(
                        self.candidates
                            .iter()
                            .map(|party| {
                                let mut label = if party.kind == "person" {
                                    format!("{} (person)", party.name)
                                } else {
                                    format!("{} {}", party.code, party.name)
                                };
                                if let Some((_, code)) = &party.holder {
                                    label.push_str(&format!(" (on supplier {code})"));
                                }
                                Choice::new(&label, format!("{}:{}", party.kind, party.id))
                            })
                            .collect(),
                    )
                    .required()
            }),
        });
        View {
            link,
            flash: self.flash.map(),
            actions,
            supplier_open: self.supplier_open,
            tax_open: self.tax_open,
            supplier_fields,
            tax_code_fields,
            supplier_company,
            tax_company,
            company_filter,
            suppliers: self.suppliers_table()?,
            tax_codes: self.tax_codes_table()?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn suppliers_table(&self) -> Result<Html> {
        let compact = self.supplier_columns.mode() == RowMode::Compact;
        let mut rows = Vec::with_capacity(self.suppliers.len() + self.shared.len());
        for supplier in &self.suppliers {
            let contact = render(&TwoLineCell {
                first: supplier.contact_name.as_deref().unwrap_or("—"),
                second: supplier.email.as_deref().filter(|_| !compact),
            })?;
            let mut row = FlexRow::new(supplier.id.to_string())
                .slot(
                    "company",
                    Html::text(&super::company_name(&self.companies, supplier.company_id)),
                )
                .slot("code", Html::text(&supplier.code))
                .slot("name", Html::text(&supplier.name))
                .slot("contact", contact)
                .slot(
                    "location",
                    Html::text(&crate::suppliers::location(supplier)),
                )
                .slot("state", bilibi_ui::active_badge(supplier.active));
            if self.can_manage_suppliers {
                row.actions = toggle(
                    &format!("supplier-toggle-{}", supplier.id),
                    "toggle_supplier",
                    supplier.id,
                    supplier.active,
                )?;
                if supplier.party_id.is_none() {
                    let value = supplier.id.to_string();
                    row.actions.push(&render(&Button {
                        id: &format!("supplier-link-{}", supplier.id),
                        button_type: "button",
                        event: "open_link",
                        name: "id",
                        value: &value,
                        body: Html::text("Link vendor"),
                        ..Button::default()
                    })?);
                }
            }
            rows.push(row);
        }
        if self.supplier_list.page == 1 {
            let search = self.supplier_list.search.to_lowercase();
            for party in &self.shared {
                if !search.is_empty()
                    && !party.code.to_lowercase().contains(&search)
                    && !party.name.to_lowercase().contains(&search)
                {
                    continue;
                }
                let href = if party.kind == "person" {
                    format!("/contacts/{}", party.id)
                } else {
                    format!("/companies/{}", party.id)
                };
                let link = render(&PartyLink {
                    kind: &party.kind,
                    id: party.id,
                    href: &href,
                    name: &party.name,
                })?;
                rows.push(
                    FlexRow::new(format!("shared-{}-{}", party.kind, party.id))
                        .slot("code", Html::text(&party.code))
                        .slot("name", link)
                        .slot("contact", Html::text("—"))
                        .slot("location", Html::text("—"))
                        .slot("state", Html::text("—")),
                );
            }
        }
        let reason = if self.can_manage_suppliers {
            "Add the first supplier above."
        } else {
            "Ask your administrator to add suppliers."
        };
        paged_table_events(
            "suppliers-table",
            "Suppliers",
            "suppliers_grid",
            &self.supplier_columns,
            &self.supplier_list,
            rows,
            self.can_manage_suppliers,
            &["name", "state", "code"],
            self.suppliers_total,
            EmptyState::missing("No suppliers yet", reason),
            "suppliers_page",
            "suppliers_filters",
        )
    }

    fn tax_codes_table(&self) -> Result<Html> {
        let mut rows = Vec::with_capacity(self.tax_codes.len());
        for tax_code in &self.tax_codes {
            let mut row = FlexRow::new(tax_code.id.to_string())
                .slot(
                    "company",
                    Html::text(&super::company_name(&self.companies, tax_code.company_id)),
                )
                .slot("code", Html::text(&tax_code.code))
                .slot("name", Html::text(&tax_code.name))
                .slot("rate", Html::text(&bilibi_locale::quantity(tax_code.rate)))
                .slot("state", bilibi_ui::active_badge(tax_code.active));
            if self.can_configure {
                row.actions = toggle(
                    &format!("tax-code-toggle-{}", tax_code.id),
                    "toggle_tax_code",
                    tax_code.id,
                    tax_code.active,
                )?;
            }
            rows.push(row);
        }
        paged_table_events(
            "tax-codes-table",
            "Tax codes",
            "tax_codes_grid",
            &self.tax_code_columns,
            &self.tax_code_list,
            rows,
            self.can_configure,
            &["name", "state", "code"],
            self.tax_codes_total,
            EmptyState::missing(
                "No tax codes yet",
                "Order lines without a tax code carry no tax.",
            ),
            "tax_codes_page",
            "tax_codes_filters",
        )
    }
}

impl LiveState<Scope, Error> for Suppliers {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.company_query = values.get("company").cloned();
                    self.supplier_list = parse(values, &SUPPLIERS)?;
                    self.tax_code_list = parse(values, &TAX_CODES)?;
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self.query(),
                rows: self.suppliers.len() + self.tax_codes.len(),
                ..LiveBody::default()
            })
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<a id="supplier-shared-{{ kind }}-{{ id }}" href="{{ href }}" class="text-link underline">{{ name }}</a>"#,
    ext = "html"
)]
struct PartyLink<'a> {
    kind: &'a str,
    id: i64,
    href: &'a str,
    name: &'a str,
}

fn state(active: bool) -> &'static str {
    if active {
        "active"
    } else {
        "inactive"
    }
}

/// The state the pressed toggle's label promised.
fn wanted(payload: &Value) -> Result<bool> {
    match payload.get("key").and_then(Value::as_str) {
        Some("activate") => Ok(true),
        Some("deactivate") => Ok(false),
        _ => Err(Error::Invalid),
    }
}

fn toggle(dom_id: &str, event: &str, id: i64, active: bool) -> Result<Html> {
    let value = id.to_string();
    render(&Button {
        id: dom_id,
        button_type: "button",
        event,
        name: "id",
        value: &value,
        // Sent as `key`: the state this label promises, whatever the row is now.
        data_key: if active { "deactivate" } else { "activate" },
        body: Html::text(if active { "Deactivate" } else { "Activate" }),
        ..Button::default()
    })
}

fn supplier_fields(
    form: &HashMap<String, String>,
    errors: &BTreeMap<String, Vec<String>>,
) -> Vec<Field> {
    SUPPLIER_FIELDS
        .iter()
        .map(|key| {
            let mut field =
                Field::in_form("supplier", key).value(form.get(*key).cloned().unwrap_or_default());
            if let Some(messages) = errors.get(*key) {
                let errors = messages.iter().map(|m| field_message(key, None, m));
                field = field.errors(errors.collect());
            }
            match *key {
                "code" => field.label("Code").required().hint("Fixed once saved."),
                "name" => field.label("Name").required(),
                "contact_name" => field.label("Contact name"),
                "email" => field.label("Email").kind(InputKind::Email),
                "phone" => field.label("Phone"),
                "address_line1" => field.label("Address line 1"),
                "address_line2" => field.label("Address line 2"),
                "address_line3" => field.label("Address line 3"),
                "locality" => field.label("Locality"),
                "postcode" => field.label("Postcode"),
                "country_iso" => field.label("Country (ISO code)"),
                _ => field.label("Division code"),
            }
        })
        .collect()
}

fn tax_code_fields(form: &HashMap<String, String>) -> Vec<Field> {
    TAX_CODE_FIELDS
        .iter()
        .map(|key| {
            let field =
                Field::in_form("tax_code", key).value(form.get(*key).cloned().unwrap_or_default());
            match *key {
                "code" => field.label("Code").hint("Fixed once saved.").required(),
                "name" => field.label("Name").required(),
                _ => field
                    .label("Rate (%)")
                    .required()
                    .attr("inputmode", "decimal")
                    .hint("A line keeps the rate it was priced with."),
            }
        })
        .collect()
}
