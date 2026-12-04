//! The Purchasing pages (Bilimbi `Purchasing.Web`): Suppliers
//! (`SuppliersLive`), Purchase requests (`RequestsLive`), Purchase orders
//! (`OrdersLive`) and order detail (`OrderLive`), live pages over
//! the [`Purchasing`] facade and shared writes. Each page reads the signed-in
//! account's company from its sealed scope, checks the capability of every
//! write-shaped event again before acting, and the operation checks it once
//! more inside the write. A refusal or a lost grant is a flash, never a
//! page-clearing error. The shared operation returns Bilimbi's sentence
//! (`Refusal::text`), so pages do not word refusals themselves.
mod calls;
mod lists;
mod order;
mod order_amend;
mod orders;
mod prices;
mod request;
mod requests;
mod returns;
mod suppliers;

use crate::Purchasing;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    FlashMap, Html, StatusKind, NO_FLASH,
};
use std::{collections::BTreeSet, sync::Arc};

pub(crate) struct Core {
    purchasing: Purchasing,
    display: Arc<bilibi_datetime::DisplayPolicy>,
    locales: Arc<bilibi_locale::Locales>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
}

pub(crate) struct Pages(Arc<Core>);
impl Pages {
    pub(crate) fn new(
        purchasing: Purchasing,
        display: Arc<bilibi_datetime::DisplayPolicy>,
        locales: Arc<bilibi_locale::Locales>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
    ) -> Self {
        Self(Arc::new(Core {
            purchasing,
            display,
            locales,
            contracts,
        }))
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
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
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
                    let mut page = returns::ReturnPage::new(self.0.clone(), request.path);
                    page.load(request.db, scope).await?;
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
                "return" => Box::new(returns::ReturnPage::new(self.0.clone(), request.path)),
                _ => return Ok(None),
            };
            Ok(Some(state))
        })
    }
}

/// The company the pages work in: the signed-in account's own (Bilimbi
/// `current_scope.user["company_id"]`). An account with none names no
/// company, which the facade answers as not found.
fn company_id(scope: &Scope) -> i64 {
    scope.current_company().map_or(0, |id| id.get())
}

/// Whether the scope holds `capability` now (Bilimbi `Authz.can/2`).
async fn can(
    db: &bilibi_database::Db,
    core: &Core,
    scope: &Scope,
    capability: &str,
) -> Result<bool> {
    Ok(capabilities(db, core, scope).await?.contains(capability))
}

/// The capabilities the scope holds now, for a page that asks after several.
async fn capabilities(
    db: &bilibi_database::Db,
    _core: &Core,
    scope: &Scope,
) -> Result<BTreeSet<&'static str>> {
    let client = db.get().await?;
    bilibi_authz::effective_capabilities(&**client, scope).await
}

/// A read the page shows as empty when the grant or the company went away
/// since mount, as Bilimbi's `load/1` assigns `[]` on any error.
fn or_empty<T>(result: Result<Vec<T>>) -> Result<Vec<T>> {
    match result {
        Err(Error::Forbidden | Error::NotFound) => Ok(Vec::new()),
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

/// A string value of a live event payload.
fn text<'a>(payload: &'a serde_json::Value, key: &str) -> &'a str {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

/// A positive record ID from a payload string, or `None` (Bilimbi
/// `Forms.integer/1`).
fn id(payload: &serde_json::Value, key: &str) -> Option<i64> {
    bilibi_ui::params::positive_id(Some(text(payload, key)))
}
