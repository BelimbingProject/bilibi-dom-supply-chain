//! Reviewed Receiving operations. The pages and AI Connect commit through
//! these handlers on the plan's transaction.
mod catalog;
mod files;
pub(crate) mod landed_costs;
mod reads;
mod support;
mod writes;

pub(crate) use files::ATTACH_FILES;
pub(crate) use writes::{
    post_revision, revision, CANCEL, CONFIGURE_KEY, CREATE, POST, REVERSE, UPDATE,
};

use crate::Receiving;
use std::sync::{Arc, OnceLock};

static RECEIVING: OnceLock<Arc<Receiving>> = OnceLock::new();

pub(crate) fn bind(receiving: Arc<Receiving>) -> bilibi_module_registry::Result<()> {
    RECEIVING.set(receiving).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate receiving agent binding".into())
    })
}

pub(crate) fn service() -> bilibi_agent_api::Result<&'static Arc<Receiving>> {
    RECEIVING
        .get()
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}
