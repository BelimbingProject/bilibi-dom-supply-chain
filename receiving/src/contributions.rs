//! Bilimbi Receiving `Contributions`: the descriptor with its facade and
//! pages services, the capability vocabulary, the five page routes and the
//! Goods receipts and Landed costs menu items.
use crate::{Receiving, MODULE, SERVICE};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::MutationBoundary;
use bilibi_events::{EventType, Events, EVENTS};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{Access, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES},
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_supply_chain_purchasing::Purchasing;
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use std::sync::Arc;

pub const VIEW: &str = "supply-chain.receiving.view";
pub const CONFIGURE: &str = "supply-chain.receiving.configuration.manage";
pub const MANAGE_RECEIPTS: &str = "supply-chain.receiving.receipts.manage";
pub const POST_RECEIPTS: &str = "supply-chain.receiving.receipts.post-receipt";
/// Receiving without stock can let a bill be matched and paid, so this is
/// never part of the everyday Staff role.
pub const RECORD_OPENING: &str = "supply-chain.receiving.opening-receipts.record";
pub const VIEW_COSTS: &str = "supply-chain.receiving.landed-costs.view";
pub const MANAGE_COSTS: &str = "supply-chain.receiving.landed-costs.manage";
pub const POST_COSTS: &str = "supply-chain.receiving.landed-costs.post-receipt";
pub const CAPABILITIES: [&str; 8] = [
    VIEW_COSTS,
    MANAGE_COSTS,
    POST_COSTS,
    VIEW,
    CONFIGURE,
    MANAGE_RECEIPTS,
    POST_RECEIPTS,
    RECORD_OPENING,
];

pub const GOODS_RECEIVED: &str = "supply_chain/receiving.goods_received";
pub const RECEIPT_REVERSED: &str = "supply_chain/receiving.receipt_reversed";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}
inventory::submit! {
    Module {
        id: MODULE, layer: Layer::Domains,
        dependencies: &["base/agent_api", "base/authz", "base/database", "base/datetime", "base/party_ids", "base/events", "base/grid", "base/locale", "base/media", "base/menu", "base/principal_directory", "base/records", "base/tenancy", "base/ui", "core/company", "core/currency", "supply_chain/purchasing"],
        migrations: &[
            ("supply-chain-receiving-001-receipts", include_str!("../migrations/001-receipts.sql")),
            ("supply-chain-receiving-002-landed-cost", include_str!("../migrations/002-landed-cost.sql")),
            ("supply-chain-receiving-003-opening-receipts", include_str!("../migrations/003-opening-receipts.sql")),
            ("supply-chain-receiving-004-receipt-attachments", include_str!("../migrations/004-receipt-attachments.sql")),
            ("supply-chain-receiving-005-receipt-delivery-notice", include_str!("../migrations/005-receipt-delivery-notice.sql")),
        ],
        services: &[Service { id: SERVICE, factory: |s| {
            let receiving = Arc::new(Receiving {
                mutations: s.get::<MutationBoundary>("base/database.mutations")?,
                purchasing: s.get::<Purchasing>(bilibi_supply_chain_purchasing::SERVICE)?,
                events: s.get::<Events>(bilibi_events::SERVICE)?,
                currencies: s.get::<bilibi_currency::Currencies>(bilibi_currency::SERVICE)?,
                media: s.get(bilibi_media::SERVICE)?,
            });
            crate::agent::bind(receiving.clone())?;
            Ok(receiving)
        } }, Service { id: PAGES, factory: |s| Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(Arc::new(crate::web::Pages::new(
            s.get::<Receiving>(SERVICE)?,
            s.get::<Purchasing>(bilibi_supply_chain_purchasing::SERVICE)?,
            s.get::<bilibi_datetime::DisplayPolicy>("base/datetime.display")?,
            s.get::<bilibi_locale::Locales>("base/locale.locales")?,
            s.get(bilibi_agent_api::page::SERVICE)?,
            s.get("base/principal_directory.directory")?,
        ).with_panels(crate::web::record_panels()?))))) }],
    }
}
inventory::submit! {
    Contribution::new(VOCABULARY, "supply_chain/receiving.vocabulary", provenance!(), &VocabularyContribution {
        domains: &["supply-chain"], verbs: &["post-receipt", "record"],
        capabilities: &[C::company(VIEW), C::company(CONFIGURE), C::company(MANAGE_RECEIPTS), C::company(POST_RECEIPTS), C::company(RECORD_OPENING), C::company(VIEW_COSTS), C::company(MANAGE_COSTS), C::company(POST_COSTS)],
        roles: &[RoleDefinition {
            code: "tenant_owner", name: "Tenant Owner",
            description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &CAPABILITIES,
        }, RoleDefinition::extension("warehouse", &[VIEW, MANAGE_RECEIPTS, POST_RECEIPTS])], system_principals: &[],
    })
}
// Warehouse is an ordinary job; Tenant Owner stays unmarked.
inventory::submit! {
    Contribution::new(bilibi_authz::ORDINARY_JOBS, "supply_chain/receiving.vocabulary", provenance!(),
        &bilibi_authz::OrdinaryJobs(&["warehouse"]))
}
inventory::submit! { Contribution::new(EVENTS, GOODS_RECEIVED, provenance!(), &EventType { version: 1 }) }
inventory::submit! { Contribution::new(EVENTS, RECEIPT_REVERSED, provenance!(), &EventType { version: 1 }) }
inventory::submit! { Contribution::new(EVENTS, crate::LANDED_COST_POSTED, provenance!(), &EventType { version: 1 }) }
inventory::submit! { Contribution::new(EVENTS, crate::LANDED_COST_REVERSED, provenance!(), &EventType { version: 1 }) }

/// The registry service ID of the module's pages.
pub(crate) const PAGES: &str = "supply_chain/receiving.pages";
/// The page paths, Bilimbi's `priv/web_routes.exs` verbatim.
pub(crate) const RECEIPTS_PATH: &str = "/supply-chain/receipts";
pub(crate) const RECEIVE_PATH: &str = "/supply-chain/receive";
pub(crate) const LANDED_COSTS_PATH: &str = "/supply-chain/landed-costs";

// Each write-shaped event names the operation the page and AI Connect share.
// Grid, dialog and column events write nothing, so they are not listed.
inventory::submit! {
    Contribution::new(PAGE_WRITES, PAGES, provenance!(), &PageWrites {
        service: PAGES,
        contracts: &[
            ("save_settings", crate::agent::CONFIGURE_KEY),
            ("save_receipt", crate::agent::CREATE),
            ("update_receipt", crate::agent::UPDATE),
            ("attach_files", crate::agent::ATTACH_FILES),
            ("confirm", crate::agent::POST),
            ("confirm", crate::agent::CANCEL),
            ("confirm", crate::agent::REVERSE),
            ("save_landed_cost", crate::agent::landed_costs::CREATE),
            ("confirm_landed_cost", crate::agent::landed_costs::POST),
            ("confirm_landed_cost", crate::agent::landed_costs::CANCEL),
            ("confirm_landed_cost", crate::agent::landed_costs::REVERSE),
        ],
        pending: Pending::None,
    })
}

inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/receiving.receipts", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: RECEIPTS_PATH, service: PAGES, operation: "receipts",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/receiving.receive", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: RECEIVE_PATH, service: PAGES, operation: "receive",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/receiving.receipt", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: "/supply-chain/receipts/{id}", service: PAGES, operation: "receipt",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/receiving.landed_costs", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: LANDED_COSTS_PATH, service: PAGES, operation: "landed_costs",
        access: Access::Capability(VIEW_COSTS), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/receiving.landed_cost", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: "/supply-chain/landed-costs/{id}", service: PAGES, operation: "landed_cost",
        access: Access::Capability(VIEW_COSTS), framed: true,
    })
}

// The "supply_chain" root and "supply_chain.warehouse" group are Purchasing's,
// a declared dependency.
bilibi_menu::contribute!(
    "supply_chain/receiving",
    MenuItem::page("supply_chain.receipts", "Goods receipts", RECEIPTS_PATH)
        .under("supply_chain.warehouse")
        .requires(Requirement::Capability(VIEW))
        .order(25)
);
bilibi_menu::contribute!(
    "supply_chain/receiving",
    MenuItem::page(
        "supply_chain.landed_costs",
        "Landed costs",
        LANDED_COSTS_PATH
    )
    .company_scoped()
    .under("supply_chain")
    .requires(Requirement::Capability(VIEW_COSTS))
    .order(27)
);

fn names_supplier<'a>(
    client: &'a dyn bilibi_tenancy::ProofClient,
    tenant: i64,
    company: i64,
    supplier: i64,
) -> bilibi_supply_chain_purchasing::SupplierRecordFuture<'a> {
    Box::pin(async move {
        Ok(client
            .query_opt(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM supply_chain_receiving_landed_costs \
                     WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3) \
                 OR EXISTS (SELECT 1 FROM supply_chain_receiving_landed_cost_charges \
                     WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3)",
                &[&tenant, &company, &supplier],
            )
            .await?
            .is_some())
    })
}
inventory::submit! {
    Contribution::new(
        bilibi_supply_chain_purchasing::SUPPLIER_RECORD_CHECKS,
        "supply_chain/receiving.landed_cost_suppliers",
        provenance!(),
        &bilibi_supply_chain_purchasing::SupplierRecordCheck { check: names_supplier },
    )
}
