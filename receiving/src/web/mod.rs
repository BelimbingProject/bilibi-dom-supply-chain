//! The Receiving pages (Bilimbi `Receiving.Web`): Goods receipts
//! (`ReceiptsLive`), Receive goods (`ReceiveLive`) and one receipt
//! (`ReceiptLive`), live pages over the [`Receiving`] facade and, for the
//! orders a receipt is taken against, Purchasing's facade. Each page reads the
//! signed-in account's own company from its sealed scope, checks the
//! capability of every write-shaped event again before acting, and the
//! operation checks it once more inside the write. A refusal or a lost grant
//! is a flash, never a page-clearing error. The shared operation returns
//! Bilimbi's sentence (`Refusal::text`), so pages do not word refusals
//! themselves.
mod calls;
mod landed_cost;
mod landed_costs;
mod lists;
mod receipt;
mod receipt_panels;
mod receipts;
mod receive;

use crate::Receiving;
use bilibi_database::{Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, EMBEDS},
    Contribution,
};
use bilibi_supply_chain_purchasing::Purchasing;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    Badge, BadgeKind, FlashMap, Html, StatusKind, NO_FLASH,
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Clone)]
pub(crate) struct RecordPanel {
    pub(crate) id: String,
    pub(crate) slot: &'static str,
    pub(crate) embed: &'static str,
    pub(crate) access: Access,
}

pub(crate) fn record_panels() -> bilibi_module_registry::Result<Vec<RecordPanel>> {
    let mut panels = Vec::new();
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
    {
        let embed = entry.get::<Embed>()?;
        if matches!(
            embed.context,
            EmbedContext::Record {
                kind: "supply_chain/receiving.receipt"
            }
        ) {
            panels.push(RecordPanel {
                id: format!(
                    "receiving-receipt-panel-{}",
                    entry.id.replace(['.', '/'], "-")
                ),
                slot: embed.slot,
                embed: entry.id,
                access: embed.access,
            });
        }
    }
    panels.sort_by(|a, b| a.embed.cmp(b.embed));
    Ok(panels)
}

pub(crate) struct Core {
    receiving: Arc<Receiving>,
    purchasing: Arc<Purchasing>,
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
        receiving: Arc<Receiving>,
        purchasing: Arc<Purchasing>,
        display: Arc<bilibi_datetime::DisplayPolicy>,
        locales: Arc<bilibi_locale::Locales>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
        directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    ) -> Self {
        Self(Arc::new(Core {
            receiving,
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
            "receipts" => Some("Goods receipts"),
            "receive" => Some("Receive goods"),
            "receipt" => Some("Goods receipt"),
            "landed_costs" => Some("Landed costs"),
            "landed_cost" => Some("Landed cost"),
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
                "receipts" => {
                    let mut page =
                        receipts::Receipts::new(self.0.clone(), request.query, request.framed)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "receive" => {
                    let mut page = receive::Receive::new(self.0.clone(), request.query);
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "receipt" => {
                    let mut page =
                        receipt::ReceiptPage::new(self.0.clone(), request.path, request.query)?;
                    page.load(request.db, scope, true).await?;
                    title = Some(page.title());
                    page.render()?
                }
                "landed_costs" => {
                    let mut page = landed_costs::LandedCosts::new(
                        self.0.clone(),
                        request.query,
                        request.framed,
                    )?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                "landed_cost" => {
                    let mut page = landed_cost::LandedCostPage::new(
                        self.0.clone(),
                        request.path,
                        request.query,
                    )?;
                    page.load(request.db, scope, true).await?;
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
                "receipts" => Box::new(receipts::Receipts::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "receive" => Box::new(receive::Receive::new(self.0.clone(), request.query)),
                "receipt" => Box::new(receipt::ReceiptPage::new(
                    self.0.clone(),
                    request.path,
                    request.query,
                )?),
                "landed_costs" => Box::new(landed_costs::LandedCosts::new(
                    self.0.clone(),
                    request.query,
                    request.framed,
                )?),
                "landed_cost" => Box::new(landed_cost::LandedCostPage::new(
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

/// The session's current company. A missing current company is not company 0:
/// that id fails company proof as invalid input and the page becomes a 400.
fn company_id(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

/// The capabilities the scope holds now (Bilimbi `Authz.can/2`), read again
/// for every write-shaped event.
async fn capabilities(db: &bilibi_database::Db, scope: &Scope) -> Result<BTreeSet<&'static str>> {
    let client = db.get().await?;
    bilibi_authz::effective_capabilities(&**client, scope).await
}

/// A read the page shows as an empty page when the grant or the company went
/// away since mount.
fn or_page<T>(
    result: Result<bilibi_supply_chain_purchasing::ListPage<T>>,
) -> Result<bilibi_supply_chain_purchasing::ListPage<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(bilibi_supply_chain_purchasing::ListPage {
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

/// A cost per unit: every decimal it holds, and at least the currency's.
pub(super) fn format_unit_cost(value: rust_decimal::Decimal, minor_units: u32) -> String {
    bilibi_locale::money(value, value.normalize().scale().max(minor_units))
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

/// A string value of a live event payload.
fn text<'a>(payload: &'a serde_json::Value, key: &str) -> &'a str {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

/// A status or kind as a person reads it (Bilimbi `Forms.label/1`).
fn label(value: &str) -> String {
    let words = value.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A receipt status badge (Bilimbi `Forms.status_kind/1`).
fn badge(status: crate::ReceiptStatus) -> Result<Html> {
    render(&Badge::status(
        match status {
            crate::ReceiptStatus::Posted => BadgeKind::Success,
            crate::ReceiptStatus::Cancelled => BadgeKind::Danger,
            crate::ReceiptStatus::Draft => BadgeKind::Neutral,
        },
        &label(status.as_str()),
    ))
}

/// A receipt's own page.
fn address(id: i64) -> String {
    format!("{}/{id}", crate::contributions::RECEIPTS_PATH)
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
    purchasing: &bilibi_supply_chain_purchasing::Purchasing,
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

/// Subset of `companies` where `scope` also holds `supply-chain.purchasing.view`.
pub(super) async fn purchasing_view_companies(
    purchasing: &bilibi_supply_chain_purchasing::Purchasing,
    db: &bilibi_database::Db,
    scope: &Scope,
    companies: &[i64],
) -> Result<Vec<i64>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    let viewable = match allowed_companies(
        purchasing,
        db,
        scope,
        bilibi_supply_chain_purchasing::VIEW,
    )
    .await
    {
        Ok(list) => list,
        Err(Error::Forbidden | Error::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let held: BTreeSet<i64> = viewable.into_iter().map(|company| company.id).collect();
    Ok(companies
        .iter()
        .copied()
        .filter(|id| held.contains(id))
        .collect())
}

/// At most one picker page of companies whose name contains `search`.
/// `writable` leaves out archived companies. `all` adds All companies, so a
/// desktop filter can leave a single company.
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

/// Which company the list is narrowed to. Never returns 0.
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

#[cfg(test)]
mod tests {
    use super::pick_company;

    #[test]
    fn no_current_company_and_no_param_lists_every_allowed_company() {
        assert_eq!(pick_company(false, "", None, &[3, 4]), None);
    }

    #[test]
    fn an_explicit_empty_company_lists_every_company_even_with_a_current_company() {
        assert_eq!(pick_company(true, "", Some(4), &[3, 4]), None);
    }

    #[test]
    fn company_zero_is_not_a_filter() {
        assert_eq!(pick_company(true, "0", Some(4), &[3, 4]), None);
        assert_eq!(pick_company(false, "", Some(0), &[3, 4]), None);
    }
}
