//! Extension hook for checking a draft purchase request before submission.
//! Extensions contribute a [`RequestSubmitGuard`] under [`REQUEST_SUBMIT_GUARDS`];
//! Purchasing runs every registered guard inside both preview and submit.
use crate::{Refusal, Request};
use bilibi_database::Result;
use bilibi_module_registry::{Consumer, Contribution, Entry};
use bilibi_ports::PortClient;
use bilibi_tenancy::Scope;
use std::{future::Future, pin::Pin};

/// Catalog consumer ID for purchase-request submit guards.
pub const REQUEST_SUBMIT_GUARDS: &str = "supply_chain/purchasing.request_submit_guards";

pub type SubmitGuardFuture<'a> =
    Pin<Box<dyn Future<Output = Result<std::result::Result<(), String>>> + Send + 'a>>;

/// Extension check invoked before a draft purchase request is submitted.
///
/// Returning `Ok(Err(message))` refuses submission with `message`.
pub struct RequestSubmitGuard {
    pub check: for<'a> fn(PortClient<'a>, &'a Scope, i64, &'a Request) -> SubmitGuardFuture<'a>,
}

fn validate(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    for entry in entries {
        entry.get::<RequestSubmitGuard>()?;
    }
    Ok(())
}

inventory::submit! {
    Consumer::new::<RequestSubmitGuard>(REQUEST_SUBMIT_GUARDS, crate::MODULE, validate)
}

fn guards() -> Vec<&'static RequestSubmitGuard> {
    let mut entries: Vec<_> = inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == REQUEST_SUBMIT_GUARDS)
        .collect();
    entries.sort_by_key(|entry| (entry.provenance.module, entry.id));
    entries
        .into_iter()
        .filter_map(|entry| entry.get::<RequestSubmitGuard>().ok())
        .collect()
}

pub(crate) async fn check(
    client: PortClient<'_>,
    scope: &Scope,
    company_id: i64,
    request: &Request,
) -> Result<std::result::Result<(), Refusal>> {
    for guard in guards() {
        if let Err(message) = (guard.check)(client, scope, company_id, request).await? {
            let text = message.trim();
            let reason = if text.is_empty() {
                "This purchase request cannot be submitted.".to_owned()
            } else {
                text.to_owned()
            };
            return Ok(Err(Refusal::SubmitRefused(reason)));
        }
    }
    Ok(Ok(()))
}
