//! Warehouse live pages (`Orders`, `Order`, `PickingLists`, `PickingListPage`,
//! `PackingLists`, and `PackingListPage`), sharing every write with AI Connect
//! through `PageContracts`.
mod calls;
mod lists;
mod order;
mod order_form;
mod order_fulfill;
mod order_view;
mod orders;
mod orders_view;
mod pack_draft;
mod packing_list;
mod packing_lists;
mod pick_draft;
mod picking_forms;
mod picking_list;
mod picking_lists;
mod picking_so_modal;
mod picking_view;
mod record_actions;
mod shipment_view;

use crate::display_names::{resolve_customers, resolve_locations, CustomerNames, LocationNames};
use crate::{PackingStatus, PickingStatus, TransferStatus, Warehouse};
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    Badge, BadgeKind, FlashMap, Html, StatusKind, NO_FLASH,
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

pub(crate) struct Core {
    warehouse: Arc<Warehouse>,
    display: Arc<bilibi_datetime::DisplayPolicy>,
    locales: Arc<bilibi_locale::Locales>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
    registry: Arc<bilibi_agent_api::Registry>,
    directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
}

impl Core {
    pub(super) async fn resolve_customers(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        refs: &[(Option<&str>, Option<i64>, Option<&str>)],
    ) -> Result<CustomerNames> {
        resolve_customers(self.warehouse.parties(), db, scope, refs).await
    }

    pub(super) async fn resolve_locations(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        companies: &[i64],
    ) -> LocationNames {
        resolve_locations(&self.registry, db, scope, companies).await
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

pub(super) fn actor_label(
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
        warehouse: Arc<Warehouse>,
        display: Arc<bilibi_datetime::DisplayPolicy>,
        locales: Arc<bilibi_locale::Locales>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
        registry: Arc<bilibi_agent_api::Registry>,
        directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    ) -> Self {
        Self(Arc::new(Core {
            warehouse,
            display,
            locales,
            contracts,
            registry,
            directory,
        }))
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "orders" => Some("Transfer orders"),
            "order" => Some("Transfer order"),
            "picking_lists" => Some("Picking lists"),
            "picking_list" => Some("Picking list"),
            "packing_lists" => Some("Packing lists"),
            "packing_list" => Some("Packing list"),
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
                "picking_lists" => {
                    let mut page = picking_lists::PickingLists::new(
                        self.0.clone(),
                        request.query,
                        request.framed,
                    )?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "picking_list" => {
                    let mut page = picking_list::PickingListPage::new(
                        self.0.clone(),
                        request.path,
                        request.query,
                    )?;
                    page.load(request.db, scope).await?;
                    title = Some(page.title());
                    page.render()?
                }
                "packing_lists" => {
                    let mut page = packing_lists::PackingLists::new(
                        self.0.clone(),
                        request.query,
                        request.framed,
                    )?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "packing_list" => {
                    let mut page = packing_list::PackingListPage::new(
                        self.0.clone(),
                        request.path,
                        request.query,
                    )?;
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
                "picking_lists" => Box::new(picking_lists::PickingLists::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "picking_list" => Box::new(picking_list::PickingListPage::new(
                    self.0.clone(),
                    request.path,
                    request.query,
                )?),
                "packing_lists" => Box::new(packing_lists::PackingLists::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "packing_list" => Box::new(packing_list::PackingListPage::new(
                    self.0.clone(),
                    request.path,
                    request.query,
                )?),
                _ => return Ok(None),
            };
            Ok(Some(state))
        })
    }
}

async fn capabilities(db: &bilibi_database::Db, scope: &Scope) -> Result<BTreeSet<&'static str>> {
    let client = db.get().await?;
    bilibi_authz::effective_capabilities(&**client, scope).await
}

fn or_empty<T>(result: Result<Vec<T>>) -> Result<Vec<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(Vec::new()),
        other => other,
    }
}

fn or_page<T>(result: Result<crate::list_page::Page<T>>) -> Result<crate::list_page::Page<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(crate::list_page::Page {
            total: 0,
            rows: Vec::new(),
        }),
        other => other,
    }
}

fn or_none<T>(result: Result<Option<T>>) -> Result<Option<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(None),
        other => other,
    }
}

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

fn text<'a>(payload: &'a serde_json::Value, key: &str) -> &'a str {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

fn label(value: &str) -> String {
    let words = value.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn badge(status: TransferStatus) -> Result<Html> {
    render(&Badge::status(
        match status {
            TransferStatus::Draft => BadgeKind::Neutral,
            TransferStatus::PartiallyShipped
            | TransferStatus::InTransit
            | TransferStatus::PartiallyReceived => BadgeKind::Warning,
            TransferStatus::Received => BadgeKind::Success,
            TransferStatus::Closed => BadgeKind::Plain,
            TransferStatus::Cancelled => BadgeKind::Danger,
        },
        &label(status.as_str()),
    ))
}

fn address(id: i64) -> String {
    format!("{}/{id}", crate::contributions::ORDERS_PATH)
}

fn picking_address(id: i64) -> String {
    format!("{}/{id}", crate::picking_contributions::PICKING_LISTS_PATH)
}

fn packing_address(id: i64) -> String {
    format!("{}/{id}", crate::picking_contributions::PACKING_LISTS_PATH)
}

fn picking_badge(status: PickingStatus) -> Result<Html> {
    render(&Badge::status(
        match status {
            PickingStatus::Draft => BadgeKind::Neutral,
            PickingStatus::InProgress => BadgeKind::Warning,
            PickingStatus::Picked => BadgeKind::Success,
            PickingStatus::Packed => BadgeKind::Plain,
            PickingStatus::Cancelled => BadgeKind::Danger,
        },
        &label(status.as_str()),
    ))
}

fn packing_badge(status: PackingStatus) -> Result<Html> {
    render(&Badge::status(
        match status {
            PackingStatus::Draft => BadgeKind::Neutral,
            PackingStatus::Packed => BadgeKind::Success,
            PackingStatus::Cancelled => BadgeKind::Danger,
        },
        &label(status.as_str()),
    ))
}

fn format_date(display: &DisplayContext, raw: &str) -> String {
    raw.parse::<jiff::civil::Date>()
        .map(|d| display.render_date(d))
        .unwrap_or_else(|_| raw.to_owned())
}

pub(super) fn format_qty(value: rust_decimal::Decimal) -> String {
    let normalized = value.normalize();
    let digits = normalized.abs().to_string();
    let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
    let mut out = String::with_capacity(digits.len() + whole.len() / 3 + 1);
    if normalized.is_sign_negative() && !normalized.is_zero() {
        out.push('-');
    }
    for (i, digit) in whole.char_indices() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    out
}

#[derive(Clone)]
pub(super) struct CompanyName {
    pub id: i64,
    pub name: String,
    pub archived: bool,
}

pub(super) async fn allowed_companies(
    warehouse: &Warehouse,
    db: &bilibi_database::Db,
    scope: &Scope,
    key: &str,
) -> Result<Vec<CompanyName>> {
    let client = db.get().await?;
    let named = warehouse.companies_holding(&**client, scope, key).await?;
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
