//! Company gate for a reviewed operation that already holds the plan's
//! mutation transaction. The same checks the facade runs before its own
//! transaction: live capability, then the writable company lock.
use crate::authorize;
use bilibi_company::WriteError;
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;

pub(super) fn read_key(capability: &str) -> &'static str {
    match capability {
        crate::MANAGE_REQUESTS => crate::VIEW_REQUESTS,
        _ => crate::VIEW,
    }
}

/// `true` when the company is writable. `false` when it is archived, so the
/// caller returns the archived outcome and the plan rolls the transaction back.
pub(crate) async fn open(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<bool> {
    authorize(tx.sql(), scope, company_id, read_key(capability)).await?;
    authorize(tx.sql(), scope, company_id, capability).await?;
    lock_company(tx.sql(), scope, company_id).await
}

pub(crate) async fn lock_company(
    sql: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    company_id: i64,
) -> Result<bool> {
    match bilibi_company::require_writable(sql, scope, company_id, true).await {
        Ok(_) => Ok(true),
        Err(WriteError::Archived) => Ok(false),
        Err(WriteError::NotFound) => Err(Error::NotFound),
        Err(WriteError::Access(error)) => Err(error),
        Err(_) => Err(Error::Internal),
    }
}
