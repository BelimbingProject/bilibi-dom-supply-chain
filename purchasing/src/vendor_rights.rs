//! The Core rights behind adding a supplier or forwarder. Each one adds or
//! links a vendor company in the shared company records, which Core protects
//! with its own rights, held through the built-in Supply chain role. This
//! module reads them up front so a page and the writes name that role instead
//! of a bare "no permission".
use crate::{Refusal, MANAGE_SUPPLIERS};
use bilibi_database::Result;
use bilibi_tenancy::Scope;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;

/// What a person is trying to do, in the words a refusal uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adding {
    /// A new supplier, which also adds its company.
    Supplier,
    /// A forwarder, which also adds its company.
    Forwarder,
    /// A supplier for a company that already exists, or a link to one.
    Link,
}

impl Adding {
    fn action(self) -> &'static str {
        match self {
            Self::Supplier => "add a supplier",
            Self::Forwarder => "add a forwarder",
            Self::Link => "link a supplier",
        }
    }

    /// Whether `granted` holds every right this needs: vendor editing, and
    /// adding a company unless the vendor company already exists.
    pub(crate) fn allowed(self, granted: &BTreeSet<&'static str>) -> bool {
        granted.contains(bilibi_company::VENDORS)
            && (self == Self::Link || granted.contains(bilibi_company::CREATE))
    }

    /// The sentence a refused person reads, naming the role to ask for.
    pub(crate) fn sentence(self) -> String {
        format!(
            "You do not have permission to {}. Ask an administrator to give you the Supply chain role.",
            self.action()
        )
    }
}

/// The refusal for a person who holds the purchasing right but not Core's.
pub(crate) async fn check(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    adding: Adding,
) -> Result<std::result::Result<(), Refusal>> {
    let granted = bilibi_authz::effective_capabilities(client, scope).await?;
    Ok(if adding.allowed(&granted) {
        Ok(())
    } else {
        Err(Refusal::NeedsSupplyChain(adding))
    })
}

/// Whether the person may open the add dialog: the purchasing right and Core's.
pub(crate) fn may_open(granted: &BTreeSet<&'static str>, adding: Adding) -> bool {
    granted.contains(MANAGE_SUPPLIERS) && adding.allowed(granted)
}
