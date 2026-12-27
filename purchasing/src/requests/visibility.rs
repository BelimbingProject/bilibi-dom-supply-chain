//! The same request boundary for lists, detail, transitions and Workflow.
use super::{from_row, COLUMNS};
use crate::Request;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use tokio_postgres::GenericClient;

/// A built-in role cannot seed a narrowed grant. Use Authz's Mine predicate
/// as a ceiling unless purchasing view is held in the record's company.
/// All request queries bind tenant and reader first, before paging or counting.
pub(crate) fn visible_rows() -> String {
    let mine = bilibi_authz::Reach::Own.predicate("r.created_by_user_id", None);
    format!("({mine} OR r.company_id = ANY($3))")
}

pub(crate) async fn full_view(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
) -> Result<Vec<i64>> {
    Ok(
        bilibi_authz::companies_reaching(client, scope, companies, &[crate::VIEW])
            .await?
            .into_iter()
            .collect(),
    )
}

/// The header only, `FOR UPDATE` when `lock`: a write reads its request
/// locked, so a transition is judged on the status it will change.
pub(super) async fn header(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    lock: bool,
) -> Result<Option<Request>> {
    let full = full_view(client, scope, &[company_id]).await?;
    let visible = visible_rows();
    client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_requests r WHERE tenant_id=$1 AND {visible} AND company_id=$4 AND id=$5{}",
                if lock { " FOR UPDATE" } else { "" }
            ),
            &[&scope.tenant(), &scope.user(), &full, &company_id, &request_id],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

pub(crate) async fn require_visible(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
) -> Result<()> {
    header(client, scope, company_id, request_id, false)
        .await?
        .map(|_| ())
        .ok_or(Error::NotFound)
}
