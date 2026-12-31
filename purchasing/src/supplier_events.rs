//! The supplier facts Purchasing publishes: a registration when a supplier is
//! bound to its Core party, and one event each time `active` flips. Every one
//! is recorded on the mutation that made the change, so it commits with it.
use crate::Supplier;
use bilibi_database::{MutationTransaction, Result};
use bilibi_events::{Events, NewEvent};
use serde_json::{json, Value};

pub(crate) use crate::party_sync::SUPPLIER_REGISTERED as REGISTERED;
pub(crate) const DEACTIVATED: &str = "supply_chain/purchasing.supplier_deactivated";
pub(crate) const REACTIVATED: &str = "supply_chain/purchasing.supplier_reactivated";

/// The supplier as every supplier event names it, read after the change.
fn identity(supplier: &Supplier) -> Value {
    json!({
        "company_id": supplier.company_id,
        "supplier_id": supplier.id,
        "party_kind": supplier.party_kind,
        "party_id": supplier.party_id,
        "code": supplier.code,
        "name": supplier.name,
    })
}

pub(crate) fn registration_key(supplier: &Supplier) -> String {
    format!("{REGISTERED}:{}:{}", supplier.company_id, supplier.id)
}

/// A number no other event key of this module holds, so a repeated fact
/// (a second link, a second deactivation) is a new event, not a duplicate.
pub(crate) async fn next_key(tx: &MutationTransaction<'_>) -> Result<i64> {
    Ok(tx
        .sql()
        .query_one(
            "SELECT nextval('supply_chain_purchasing_order_snapshot_seq')",
            &[],
        )
        .await?
        .get(0))
}

pub(crate) async fn register(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    supplier: &Supplier,
    key: String,
) -> Result<()> {
    record(events, tx, REGISTERED, supplier, &key).await
}

/// Records `supplier_deactivated` or `supplier_reactivated` when `active`
/// differs from what it was, and nothing when it does not. A supplier created
/// or linked inactive passes `true`: its registration says nothing about
/// `active`, so the deactivation follows it.
pub(crate) async fn status_changed(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    was_active: bool,
    supplier: &Supplier,
) -> Result<()> {
    if was_active == supplier.active {
        return Ok(());
    }
    let name = if supplier.active {
        REACTIVATED
    } else {
        DEACTIVATED
    };
    let seq = next_key(tx).await?;
    let key = format!("{name}:{}:{}:{seq}", supplier.company_id, supplier.id);
    record(events, tx, name, supplier, &key).await
}

async fn record(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    name: &'static str,
    supplier: &Supplier,
    key: &str,
) -> Result<()> {
    events
        .record(
            tx,
            NewEvent {
                name,
                subject: &format!("supplier:{}", supplier.id),
                key,
                payload: identity(supplier),
            },
        )
        .await?;
    Ok(())
}
