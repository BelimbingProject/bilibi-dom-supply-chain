//! Which records name a supplier row. Purchasing checks its own tables; a
//! module built on it contributes a [`SupplierRecordCheck`] under
//! [`SUPPLIER_RECORD_CHECKS`], so a Core party only moves off a row nothing
//! names.
use bilibi_database::{Error, Result};
use bilibi_module_registry::{Consumer, Contribution, Entry};
use bilibi_tenancy::ProofClient;
use std::{future::Future, pin::Pin};

/// Catalog consumer ID for supplier record checks.
pub const SUPPLIER_RECORD_CHECKS: &str = "supply_chain/purchasing.supplier_record_checks";

pub type SupplierRecordFuture<'a> = Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>>;

/// Whether the contributing module holds any record naming the supplier, given
/// the tenant, company and supplier IDs.
pub struct SupplierRecordCheck {
    pub check: for<'a> fn(&'a dyn ProofClient, i64, i64, i64) -> SupplierRecordFuture<'a>,
}

fn validate(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    for entry in entries {
        entry.get::<SupplierRecordCheck>()?;
    }
    Ok(())
}

inventory::submit! {
    Consumer::new::<SupplierRecordCheck>(SUPPLIER_RECORD_CHECKS, crate::MODULE, validate)
}

pub(crate) async fn any(
    client: &dyn ProofClient,
    tenant: i64,
    company_id: i64,
    supplier_id: i64,
) -> Result<bool> {
    let own = client
        .query_opt(
            "SELECT 1 WHERE EXISTS (SELECT 1 FROM supply_chain_purchasing_orders \
                 WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3) \
             OR EXISTS (SELECT 1 FROM supply_chain_purchasing_order_charges \
                 WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3) \
             OR EXISTS (SELECT 1 FROM supply_chain_purchasing_price_agreements \
                 WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3)",
            &[&tenant, &company_id, &supplier_id],
        )
        .await?;
    if own.is_some() {
        return Ok(true);
    }
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == SUPPLIER_RECORD_CHECKS)
    {
        let records = entry
            .get::<SupplierRecordCheck>()
            .map_err(|_| Error::Internal)?;
        if (records.check)(client, tenant, company_id, supplier_id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}
