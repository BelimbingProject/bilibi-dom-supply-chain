//! The Purchasing pages. Paths, the menu and what each page offers are in
//! `README.md` under Pages and menu. A page lists every operating company
//! covered by both desk access and the role. The current desk only pre-selects
//! a filter and a new record.
//! Each page checks the capability of every write-shaped event again before
//! acting, and the operation checks it once more inside the write. A refusal
//! or a lost grant is a flash, never a page-clearing error. The shared
//! operation returns Bilimbi's sentence (`Refusal::text`), so pages do not
//! word refusals themselves.
mod attachments;
mod calls;
mod deliveries;
mod delivery_detail;
pub(crate) mod delivery_documents;
mod delivery_notice;
mod item_fill;
mod line_draft;
mod line_editor;
mod lists;
mod order;
mod order_amend;
mod order_confirm;
mod order_currency;
mod order_panels;
mod order_prices;
mod orders;
pub(crate) mod portal;
mod prices;
mod request;
mod request_actions;
mod request_draft;
mod requests;
mod return_detail;
mod returns;
mod suppliers;

use crate::Purchasing;
use bilibi_database::{Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, EMBEDS},
    Contribution,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    Choice, Combobox, FilterToolbar, FlashMap, Html, StatusKind, ToolbarControl, NO_FLASH,
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Clone)]
pub(crate) struct RecordPanel {
    pub(crate) kind: &'static str,
    pub(crate) id: String,
    pub(crate) slot: &'static str,
    pub(crate) embed: &'static str,
    pub(crate) access: Access,
}

/// The record kinds another module may put a panel on.
const ORDER_PANELS: &str = "supply_chain/purchasing.order";
const RETURN_PANELS: &str = "supply_chain/purchasing.return";

pub(crate) fn record_panels() -> bilibi_module_registry::Result<Vec<RecordPanel>> {
    let mut panels = Vec::new();
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
    {
        let embed = entry.get::<Embed>()?;
        let EmbedContext::Record { kind } = embed.context else {
            continue;
        };
        let record = match kind {
            ORDER_PANELS => "order",
            RETURN_PANELS => "return",
            _ => continue,
        };
        panels.push(RecordPanel {
            kind,
            id: format!(
                "purchasing-{record}-panel-{}",
                entry.id.replace(['.', '/'], "-")
            ),
            slot: embed.slot,
            embed: entry.id,
            access: embed.access,
        });
    }
    panels.sort_by(|a, b| a.embed.cmp(b.embed));
    Ok(panels)
}

pub(crate) struct Core {
    purchasing: Purchasing,
    display: Arc<bilibi_datetime::DisplayPolicy>,
    locales: Arc<bilibi_locale::Locales>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
    directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    panels: Vec<RecordPanel>,
}

impl Core {
    pub(super) async fn display_context(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<bilibi_datetime::DisplayContext> {
        let client = db.get().await?;
        let locale = self.locales.resolve(&**client, scope, None).await?.locale;
        self.display.display(&**client, scope, None, locale).await
    }

    pub(super) async fn resolve_users(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        ids: impl IntoIterator<Item = i64>,
    ) -> Result<HashMap<i64, String>> {
        use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query};
        let mut refs = Vec::new();
        let mut unique = Vec::new();
        for id in ids {
            if id > 0 && !unique.contains(&id) {
                if let Ok(principal) = PrincipalRef::new(PrincipalKind::User, id) {
                    unique.push(id);
                    refs.push(principal);
                }
            }
        }
        if refs.is_empty() {
            return Ok(HashMap::new());
        }
        let client = db.get().await?;
        let ranked = self
            .directory
            .rank(&**client, scope, &refs, &Query::default())
            .await
            .ok();
        Ok(unique
            .into_iter()
            .zip(refs)
            .map(|(id, principal)| {
                let label = ranked
                    .as_ref()
                    .map(|r| r.label(principal))
                    .unwrap_or_else(|| principal.durable_label());
                (id, label)
            })
            .collect())
    }
}

pub(crate) fn actor_label(
    names: &HashMap<i64, String>,
    user_id: i64,
    impersonator_id: Option<i64>,
) -> String {
    let lookup = |id: i64| {
        names.get(&id).cloned().unwrap_or_else(|| {
            bilibi_principal_directory::PrincipalRef::new(
                bilibi_principal_directory::PrincipalKind::User,
                id,
            )
            .map(|p| p.durable_label())
            .unwrap_or_else(|_| format!("Account {id}"))
        })
    };
    let user = lookup(user_id);
    match impersonator_id.filter(|id| *id > 0) {
        Some(imp) => format!("{user} (via {})", lookup(imp)),
        None => user,
    }
}

pub(crate) struct Pages(Arc<Core>);
impl Pages {
    pub(crate) fn new(
        purchasing: Purchasing,
        display: Arc<bilibi_datetime::DisplayPolicy>,
        locales: Arc<bilibi_locale::Locales>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
        directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    ) -> Self {
        Self(Arc::new(Core {
            purchasing,
            display,
            locales,
            contracts,
            directory,
            panels: Vec::new(),
        }))
    }

    pub(crate) fn with_panels(mut self, panels: Vec<RecordPanel>) -> Self {
        if let Some(core) = Arc::get_mut(&mut self.0) {
            core.panels = panels;
        }
        self
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "suppliers" => Some("Suppliers"),
            "requests" => Some("Purchase requests"),
            "request" => Some("Purchase request"),
            "orders" => Some("Purchase orders"),
            "order" => Some("Purchase order"),
            "prices" => Some("Price agreements"),
            "returns" => Some("Purchase returns"),
            "return" => Some("Purchase return"),
            "deliveries" => Some("Delivery notices"),
            "delivery" => Some("Delivery notice"),
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            if self.title(request.operation).is_none() {
                return Err(Error::NotFound);
            }
            let mut title = None;
            let html = match request.operation {
                "orders" => {
                    let mut page =
                        orders::Orders::new(self.0.clone(), request.query, request.framed)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "order" => {
                    let mut page =
                        order::OrderPage::new(self.0.clone(), request.path, request.query)?;
                    page.load(request.db, scope, true).await?;
                    title = Some(page.title());
                    page.render()?
                }
                "suppliers" => {
                    let mut page = suppliers::Suppliers::new(self.0.clone(), request.query)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "requests" => {
                    let mut page =
                        requests::Requests::new(self.0.clone(), request.query, request.framed)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "request" => {
                    let mut page = request::RequestPage::new(self.0.clone(), request.path);
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "prices" => {
                    let mut page = prices::Prices::new(self.0.clone(), request.query)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "returns" => {
                    let mut page =
                        returns::Returns::new(self.0.clone(), request.query, request.framed)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "return" => {
                    let mut page = return_detail::ReturnPage::new(self.0.clone(), request.path);
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "deliveries" => {
                    let mut page = deliveries::Deliveries::new(self.0.clone(), request.query)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "delivery" => {
                    let mut page = delivery_notice::NoticePage::new(self.0.clone(), request.path);
                    page.load(request.db, scope).await?;
                    title = Some(page.title());
                    page.render()?
                }
                _ => return Err(Error::NotFound),
            };
            Ok(PageBody {
                html,
                live: true,
                title,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let state: Box<dyn LiveState<Scope, Error>> = match request.operation {
                "orders" => Box::new(orders::Orders::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "order" => Box::new(order::OrderPage::new(
                    self.0.clone(),
                    request.path,
                    request.query,
                )?),
                "suppliers" => Box::new(suppliers::Suppliers::new(self.0.clone(), request.query)?),
                "requests" => Box::new(requests::Requests::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "request" => Box::new(request::RequestPage::new(self.0.clone(), request.path)),
                "prices" => Box::new(prices::Prices::new(self.0.clone(), request.query)?),
                "returns" => Box::new(returns::Returns::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "return" => Box::new(return_detail::ReturnPage::new(self.0.clone(), request.path)),
                "deliveries" => {
                    Box::new(deliveries::Deliveries::new(self.0.clone(), request.query)?)
                }
                "delivery" => Box::new(delivery_notice::NoticePage::new(
                    self.0.clone(),
                    request.path,
                )),
                _ => return Ok(None),
            };
            Ok(Some(state))
        })
    }
}

/// Whether the scope holds `capability` now (Bilimbi `Authz.can/2`).
async fn can(db: &bilibi_database::Db, scope: &Scope, capability: &str) -> Result<bool> {
    Ok(capabilities(db, scope).await?.contains(capability))
}

/// The capabilities the scope holds now, for a page that asks after several.
async fn capabilities(db: &bilibi_database::Db, scope: &Scope) -> Result<BTreeSet<&'static str>> {
    let client = db.get().await?;
    bilibi_authz::effective_capabilities(&**client, scope).await
}

/// The same in the company that owns a record, for the record's own page: a
/// bell link opens records of companies other than the reader's desk.
async fn capabilities_in(
    db: &bilibi_database::Db,
    scope: &Scope,
    company: i64,
) -> Result<BTreeSet<&'static str>> {
    let client = db.get().await?;
    let grants = bilibi_authz::effective_grants_in_company(&**client, scope, Some(company)).await?;
    Ok(grants.allowed)
}

fn can_open_approval_rules(granted: &BTreeSet<&'static str>) -> bool {
    granted.contains(crate::MANAGE_APPROVAL_RULES) && granted.contains("workflow.approvals.view")
}

/// A read the page shows as empty when the grant or the company went away
/// since mount, as Bilimbi's `load/1` assigns `[]` on any error.
fn or_empty<T>(result: Result<Vec<T>>) -> Result<Vec<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(Vec::new()),
        other => other,
    }
}

fn or_page<T>(result: Result<crate::ListPage<T>>) -> Result<crate::ListPage<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(crate::ListPage {
            rows: vec![],
            total: 0,
        }),
        other => other,
    }
}

/// The one message a page shows, and the flash-group dismissal that clears it.
#[derive(Default)]
struct Flash(Option<(StatusKind, String)>);
impl Flash {
    fn success(&mut self, message: impl Into<String>) {
        self.0 = Some((StatusKind::Success, message.into()));
    }
    fn error(&mut self, message: impl Into<String>) {
        self.0 = Some((StatusKind::Error, message.into()));
    }
    fn forbidden(&mut self, action: &str) {
        self.error(bilibi_ui::forbidden(action));
    }
    fn clear(&mut self, key: Option<&str>) {
        if self
            .0
            .as_ref()
            .is_some_and(|(kind, _)| Some(kind.name()) == key)
        {
            self.0 = None;
        }
    }
    fn map(&self) -> FlashMap<'_> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.0 {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Warning => flash.warning = message,
                StatusKind::Info => flash.info = message,
            }
        }
        flash
    }
}

fn render(fragment: &impl askama::Template) -> Result<Html> {
    Html::render(fragment).map_err(|_| Error::Internal)
}

/// A unit price with every decimal it holds and at least two: `4.50`,
/// `0.0125`. An amount of money uses `bilibi_locale::money` instead, which
/// rounds.
pub(super) fn format_price(value: rust_decimal::Decimal) -> String {
    // money-rounding: nothing is rounded, every decimal shows; two is the floor.
    bilibi_locale::money_in_full(value, 2)
}

pub(super) fn format_date(display: &bilibi_datetime::DisplayContext, raw: &str) -> String {
    raw.parse::<jiff::civil::Date>()
        .map(|d| display.render_date(d))
        .unwrap_or_else(|_| raw.to_owned())
}

pub(super) fn date_cell(
    display: &bilibi_datetime::DisplayContext,
    raw: Option<&str>,
) -> bilibi_ui::Cell {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(iso) => match iso.parse::<jiff::civil::Date>() {
            Ok(date) => bilibi_ui::Cell::date(iso, &display.render_date(date)),
            Err(_) => bilibi_ui::Cell::text(iso),
        },
        None => bilibi_ui::Cell::text("—"),
    }
}

/// Keep each submitted field intact for codepoint validation.
/// The shared query-form coercion drops values over 1 KiB; optional address
/// fields must instead be refused when too long, never silently discarded.
pub(super) fn form_values(
    payload: &serde_json::Value,
    namespace: &str,
    fields: &[&str],
) -> HashMap<String, String> {
    fields
        .iter()
        .filter_map(|field| {
            let value = payload.get(format!("{namespace}[{field}]"))?.as_str()?;
            Some(((*field).to_owned(), value.to_owned()))
        })
        .collect()
}

/// A string value of a live event payload.
fn text<'a>(payload: &'a serde_json::Value, key: &str) -> &'a str {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

/// What a row's switch sends: the row and the state a press asks for, so a
/// page drawn before someone else's change cannot set the opposite.
fn switch_value(id: i64, on: bool) -> String {
    format!("{id}:{}", if on { "off" } else { "on" })
}

/// The row a pressed switch names and the state it asks for.
fn switch_press(payload: &serde_json::Value, key: &str) -> Option<(i64, bool)> {
    let (id, state) = text(payload, key).split_once(':')?;
    let on = match state {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    Some((bilibi_ui::params::positive_id(Some(id))?, on))
}

/// A positive record ID from a payload string, or `None` (Bilimbi
/// `Forms.integer/1`).
fn id(payload: &serde_json::Value, key: &str) -> Option<i64> {
    bilibi_ui::params::positive_id(Some(text(payload, key)))
}

#[derive(Clone)]
pub(super) struct CompanyName {
    pub id: i64,
    pub name: String,
    pub archived: bool,
}

/// Live companies of the tenant where `scope` holds `key`, named by Core
/// Company's directory. Ids are positive.
pub(super) async fn allowed_companies(
    purchasing: &crate::Purchasing,
    db: &bilibi_database::Db,
    scope: &Scope,
    key: &str,
) -> Result<Vec<CompanyName>> {
    let client = db.get().await?;
    let named = purchasing.companies_holding(&**client, scope, key).await?;
    Ok(named
        .into_iter()
        .filter_map(|company| {
            let id = company.id.get();
            (id > 0).then_some(CompanyName {
                id,
                name: company.name,
                archived: company.archived,
            })
        })
        .collect())
}

/// At most one picker page of companies whose name contains `search`.
/// `writable` leaves out archived companies. `picked` stays in the list.
/// `all` adds All companies, so a desktop filter can leave a single company.
pub(super) fn company_choices(
    companies: &[CompanyName],
    search: &str,
    picked: Option<i64>,
    writable: bool,
    all: bool,
) -> Vec<bilibi_ui::Choice> {
    let needle = search.trim().to_lowercase();
    let matches = |company: &CompanyName| {
        company.id > 0
            && (!writable || !company.archived)
            && (needle.is_empty() || company.name.to_lowercase().contains(&needle))
    };
    let mut hits: Vec<&CompanyName> = companies
        .iter()
        .filter(|company| matches(company))
        .take(bilibi_tenancy::OrganisationSearch::HITS)
        .collect();
    if let Some(id) = picked.filter(|id| *id > 0) {
        if !hits.iter().any(|company| company.id == id) {
            if let Some(company) = companies.iter().find(|company| {
                company.id == id && company.id > 0 && (!writable || !company.archived)
            }) {
                hits.insert(0, company);
            }
        }
    }
    let mut choices = Vec::new();
    if all && (needle.is_empty() || "all companies".contains(&needle)) {
        choices.push(bilibi_ui::Choice::new("All companies", ""));
    }
    choices.extend(
        hits.into_iter()
            .map(|company| bilibi_ui::Choice::new(&company.name, company.id.to_string())),
    );
    choices
}

/// Which company the list is narrowed to. A missing query key pre-selects the
/// current company when that company is allowed. An explicit empty value means
/// every allowed company. The result is never 0.
pub(super) fn pick_company(
    query_has_company: bool,
    raw: &str,
    current: Option<i64>,
    allowed: &[i64],
) -> Option<i64> {
    let allowed_id = |id: i64| id > 0 && allowed.contains(&id);
    if query_has_company {
        raw.parse().ok().filter(|id| allowed_id(*id))
    } else {
        current.filter(|id| allowed_id(*id))
    }
}

/// Companies the list is narrowed to. `None` means every allowed company.
pub(super) struct Reach {
    pub companies: Vec<CompanyName>,
    pub selected: Option<i64>,
}

pub(super) async fn reach(
    purchasing: &crate::Purchasing,
    db: &bilibi_database::Db,
    scope: &Scope,
    key: &str,
    query_has_company: bool,
    raw: &str,
) -> Result<Reach> {
    let companies = allowed_companies(purchasing, db, scope, key).await?;
    let allowed: Vec<i64> = companies.iter().map(|company| company.id).collect();
    let selected = pick_company(
        query_has_company,
        raw,
        scope.current_company().map(|id| id.get()),
        &allowed,
    );
    Ok(Reach {
        companies,
        selected,
    })
}

pub(super) fn listed_ids(reach: &Reach) -> Vec<i64> {
    match reach.selected {
        Some(id) if id > 0 => vec![id],
        _ => reach.companies.iter().map(|company| company.id).collect(),
    }
}

/// A writable company named by the form, or `None` when it is blank, archived
/// or not among the companies the role reaches. Never returns 0.
pub(super) fn chosen_company(companies: &[CompanyName], raw: Option<&str>) -> Option<i64> {
    let id = raw?.parse::<i64>().ok()?;
    companies
        .iter()
        .any(|company| company.id == id && id > 0 && !company.archived)
        .then_some(id)
}

/// Puts the desk, or the only writable company, on the form when the field
/// is still absent.
pub(super) fn ensure_form_company(
    form: &mut HashMap<String, String>,
    key: &str,
    companies: &[CompanyName],
    current: Option<i64>,
) {
    if form.contains_key(key) {
        return;
    }
    let writable: Vec<i64> = companies
        .iter()
        .filter(|company| company.id > 0 && !company.archived)
        .map(|company| company.id)
        .collect();
    if let Some(id) = pick_company(false, "", current, &writable) {
        form.insert(key.to_owned(), id.to_string());
    }
}

pub(super) fn company_name(companies: &[CompanyName], id: i64) -> String {
    companies
        .iter()
        .find(|company| company.id == id)
        .map(|company| company.name.clone())
        .unwrap_or_else(|| "—".into())
}

pub(super) fn company_combobox(
    id: &str,
    name: &str,
    companies: &[CompanyName],
    selected: &str,
) -> Result<Html> {
    let mut combo = Combobox::new(id, name)
        .label("Company")
        .value(selected)
        .options(company_choices(
            companies,
            "",
            selected.parse().ok(),
            true,
            false,
        ));
    combo.attrs.required = true;
    render(&combo)
}

pub(super) fn company_filter(
    id: &str,
    companies: &[CompanyName],
    selected: &str,
    search: &str,
) -> Result<Html> {
    let picked = companies
        .iter()
        .find(|company| company.id.to_string() == selected)
        .map(|company| Choice::new(&company.name, selected))
        .unwrap_or_else(|| Choice::new("All companies", ""));
    render(&FilterToolbar::new(
        id,
        vec![ToolbarControl::combobox(
            id,
            "company",
            "Company",
            &picked,
            "",
            search,
            company_choices(companies, search, picked.value.parse().ok(), false, true),
        )],
    ))
}

/// Search plus the company combobox, on one toolbar.
#[allow(clippy::too_many_arguments)]
pub(super) fn list_toolbar(
    id: &str,
    search_id: &str,
    search_label: &str,
    placeholder: &str,
    list: &bilibi_ui::ListState,
    companies: &[CompanyName],
    selected: &str,
    company_search: &str,
) -> Result<Html> {
    let form = list.filters_form();
    let picked = companies
        .iter()
        .find(|company| company.id.to_string() == selected)
        .map(|company| Choice::new(&company.name, selected))
        .unwrap_or_else(|| Choice::new("All companies", ""));
    render(&FilterToolbar::new(
        id,
        vec![
            ToolbarControl::search(
                search_id,
                "search",
                search_label,
                form.get("search").map_or("", String::as_str),
                placeholder,
            ),
            ToolbarControl::combobox(
                &format!("{id}-company"),
                "company",
                "Company",
                &picked,
                "",
                company_search,
                company_choices(
                    companies,
                    company_search,
                    picked.value.parse().ok(),
                    false,
                    true,
                ),
            ),
        ],
    ))
}

/// The session's current company, for a page that still works one company at
/// a time (delivery notices, landed costs). A missing current company is not
/// company 0: that id fails company proof as invalid input and the page becomes
/// a 400.
fn company_id(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

fn missing_company(flash: &mut Flash) {
    // TODO(copy): a sentence for a new record whose company was not chosen.
    flash.error("Choose a company first.");
}
