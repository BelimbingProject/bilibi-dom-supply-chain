//! Reviewed Warehouse operations. Pages and AI Connect commit through these
//! handlers on the plan's transaction.
mod catalog;
mod reads;
mod support;
mod writes;

pub(crate) use writes::{CANCEL, CLOSE, CONFIGURE_KEY, CREATE, RECEIVE_OP, SHIP_OP, UPDATE};

use crate::Warehouse;
use std::sync::{Arc, OnceLock};

static WAREHOUSE: OnceLock<Arc<Warehouse>> = OnceLock::new();

pub(crate) fn bind(warehouse: Arc<Warehouse>) -> bilibi_module_registry::Result<()> {
    WAREHOUSE.set(warehouse).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate warehouse agent binding".into())
    })
}

pub(crate) fn service() -> bilibi_agent_api::Result<&'static Arc<Warehouse>> {
    WAREHOUSE
        .get()
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}
