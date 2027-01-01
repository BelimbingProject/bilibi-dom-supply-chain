//! Contributions for SupplyChain.Warehouse: module descriptor, capabilities,
//! settings, versioned domain events, Grid/Records/Search, routes, page writes
//! and menu entry under Supply chain → Warehouse.
use crate::events::{ORDER_CLOSED, PACKING_COMPLETED, RECEIPT_RECEIVED, SHIPMENT_SHIPPED};
use crate::{Warehouse, MODULE, SERVICE};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::{Error, MutationBoundary};
use bilibi_events::{EventType, Events, EVENTS};
use bilibi_grid::{Field, FieldType, GridContribution, Source, TableDecl};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{
        Access, CompanyScope, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES,
    },
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_settings::{Definition, Editor, ScopeKind, Settings, Validator, ValueType, DEFINITIONS};
use bilibi_tenancy::{ProofClient, ProofFuture, ReadClient, Scope};
use bilibi_ui::page::PageService;
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::Arc};

pub const VIEW: &str = "supply-chain.warehouse.view";
pub const CONFIGURE: &str = "supply-chain.warehouse.configuration.manage";
pub const MANAGE: &str = "supply-chain.warehouse.transfers.manage";
pub const SHIP: &str = "supply-chain.warehouse.transfers.ship";
pub const RECEIVE: &str = "supply-chain.warehouse.transfers.receive";
pub const PICKING_MANAGE: &str = "supply-chain.warehouse.picking.manage";
pub const PICK: &str = "supply-chain.warehouse.picking.pick";
pub const PACK: &str = "supply-chain.warehouse.packing.pack";
pub const CAPABILITIES: [&str; 8] = [
    VIEW,
    CONFIGURE,
    MANAGE,
    SHIP,
    RECEIVE,
    PICKING_MANAGE,
    PICK,
    PACK,
];

pub const IN_TRANSIT_LOCATION_KEY: &str = "supply_chain.warehouse.in_transit_location_code";
pub const DEFAULT_PICKING_LOCATION_KEY: &str =
    "supply_chain.warehouse.default_picking_location_code";
pub const TRANSFER_ORDER_RECORD_KIND: &str = "supply_chain.warehouse.transfer_order";
pub use crate::picking_contributions::{PACKING_LIST_RECORD_KIND, PICKING_LIST_RECORD_KIND};
const TRANSFER_ORDER_TABLE: &str = "supply_chain_warehouse_transfer_orders";

pub(crate) const PAGES: &str = "supply_chain/warehouse.pages";
pub(crate) const ORDERS_PATH: &str = "/supply-chain/transfer-orders";
pub(crate) const ORDER_PATH: &str = "/supply-chain/transfer-orders/{id}";

const TENANT_OR_COMPANY: &[ScopeKind] = &[ScopeKind::Tenant, ScopeKind::Company];

pub(crate) fn location_valid(value: &Value) -> bool {
    value.is_null()
        || value.as_str().is_some_and(|code| {
            let length = code.chars().count();
            (1..=64).contains(&length)
                && code == code.trim()
                && code == code.to_uppercase()
                && code.chars().all(|c| !c.is_control())
        })
}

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
        id: MODULE,
        layer: Layer::Domains,
        dependencies: &[
            "base/agent_api",
            "base/artifacts",
            "base/authz",
            "base/branding",
            "base/database",
            "base/datetime",
            "base/events",
            "base/grid",
            "base/locale",
            "base/menu",
            "base/party_ids",
            "base/ports",
            "base/principal_directory",
            "base/records",
            "base/search",
            "base/settings",
            "base/templates",
            "base/tenancy",
            "base/ui",
            "core/company",
        ],
        migrations: &[
            (
                "supply-chain-warehouse-001-transfer-orders",
                include_str!("../migrations/001-transfer-orders.sql"),
            ),
            (
                "supply-chain-warehouse-002-picking-and-packing",
                include_str!("../migrations/002-picking-and-packing.sql"),
            ),
            (
                "supply-chain-warehouse-003-sales-order-line-event-uniqueness",
                include_str!("../migrations/003-sales-order-line-event-uniqueness.sql"),
            ),
            (
                "supply-chain-warehouse-004-packing-delivery-match",
                include_str!("../migrations/004-packing-delivery-match.sql"),
            ),
        ],
        services: &[
            Service {
                id: SERVICE,
                factory: |s| {
                    let modules = bilibi_module_registry::discover()?;
                    let catalog = bilibi_module_registry::Catalog::discover(&modules)?;
                    let warehouse = Arc::new(Warehouse {
                        ports: s.get(bilibi_ports::SERVICE)?,
                        commerce_mounted: modules.iter().any(|module| module.id == "commerce/sales"),
                        shipments: catalog.entries::<crate::ExternalShipments>(crate::EXTERNAL_SHIPMENTS)?
                            .first().map(|entry| entry.get()).transpose()?,
                        mutations: s.get::<MutationBoundary>("base/database.mutations")?,
                        events: s.get::<Events>(bilibi_events::SERVICE)?,
                        settings: s.get::<Settings>("base/settings.store")?,
                        parties: s.get::<bilibi_tenancy::PartyProofs>("base/tenancy.parties")?,
                    });
                    crate::agent::bind(warehouse.clone())?;
                    Ok(warehouse)
                },
            },
            Service {
                id: crate::picking_print::SERVICE,
                factory: |s| {
                    Ok(Arc::new(bilibi_ui::download::DownloadService::<Scope, Error>(
                        Arc::new(crate::picking_print::PickingPrint::new(
                            s.get::<Warehouse>(SERVICE)?,
                            s.get("base/artifacts.store")?,
                            s.get(bilibi_templates::SERVICE)?,
                            s.get(bilibi_branding::SERVICE)?,
                            s.get("base/settings.store")?,
                            s.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?,
                        )),
                    )))
                },
            },
            Service {
                id: crate::packing_print::SERVICE,
                factory: |s| {
                    Ok(Arc::new(bilibi_ui::download::DownloadService::<Scope, Error>(
                        Arc::new(crate::packing_print::PackingPrint::new(
                            s.get::<Warehouse>(SERVICE)?,
                            s.get("base/artifacts.store")?,
                            s.get(bilibi_templates::SERVICE)?,
                            s.get(bilibi_branding::SERVICE)?,
                            s.get("base/settings.store")?,
                            s.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?,
                        )),
                    )))
                },
            },
            Service {
                id: PAGES,
                factory: |s| {
                    Ok(Arc::new(PageService::<Scope, Error>(Arc::new(
                        crate::web::Pages::new(
                            s.get::<Warehouse>(SERVICE)?,
                            s.get::<bilibi_datetime::DisplayPolicy>("base/datetime.display")?,
                            s.get::<bilibi_locale::Locales>("base/locale.locales")?,
                            s.get(bilibi_agent_api::page::SERVICE)?,
                            s.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?,
                            s.get("base/principal_directory.directory")?,
                        ),
                    ))))
                },
            },
        ],
    }
}

inventory::submit! {
    Contribution::new(
        VOCABULARY,
        "supply_chain/warehouse.vocabulary",
        provenance!(),
        &VocabularyContribution {
            domains: &["supply-chain"],
            verbs: &["ship", "receive", "pick", "pack"],
            capabilities: &[
                C::company(VIEW),
                C::company(CONFIGURE),
                C::company(MANAGE),
                C::company(SHIP),
                C::company(RECEIVE),
                C::company(PICKING_MANAGE),
                C::company(PICK),
                C::company(PACK),
            ],
            roles: &[
                RoleDefinition {
                    code: "tenant_owner",
                    name: "Tenant Owner",
                    description: "Contributed system role; reconciled explicitly",
                    grant_all: false,
                    capabilities: &CAPABILITIES,
                },
                RoleDefinition {
                    code: "warehouse",
                    name: "Warehouse",
                    description: "Receive goods, transfer stock, pick and pack shipments.",
                    grant_all: false,
                    capabilities: &[VIEW, MANAGE, SHIP, RECEIVE, PICKING_MANAGE, PICK, PACK],
                },
            ],
            system_principals: &[],
        },
    )
}

// Warehouse is an ordinary job; Tenant Owner stays unmarked.
inventory::submit! {
    Contribution::new(
        bilibi_authz::ORDINARY_JOBS,
        "supply_chain/warehouse.vocabulary",
        provenance!(),
        &bilibi_authz::OrdinaryJobs(&["warehouse"]),
    )
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        IN_TRANSIT_LOCATION_KEY,
        provenance!(),
        &Definition {
            value_type: ValueType::String,
            scopes: TENANT_OR_COMPANY,
            default: || json!(null),
            nullable: true,
            encrypted: false,
            minimum: None,
            maximum: None,
            validator: Some(Validator {
                accepts: location_valid,
                message: "Enter a location code in uppercase, or leave this empty",
            }),
            editor: Some(Editor {
                group: "Supply chain",
                label: "Default in-transit location",
                help: "Location code holding shipped transfer goods until received (for example IN-TRANSIT).",
                capability: Some(CONFIGURE),
                reveal_duration_ms: 5_000,
            }),
        }
        .manage_capability(CONFIGURE),
    )
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        DEFAULT_PICKING_LOCATION_KEY,
        provenance!(),
        &Definition {
            value_type: ValueType::String,
            scopes: TENANT_OR_COMPANY,
            default: || json!(null),
            nullable: true,
            encrypted: false,
            minimum: None,
            maximum: None,
            validator: Some(Validator {
                accepts: location_valid,
                message: "Enter a location code in uppercase, or leave this empty",
            }),
            editor: Some(Editor {
                group: "Supply chain",
                label: "Default picking location",
                help: "Location code used on new outbound picking lists (for example MAIN-WH).",
                capability: Some(CONFIGURE),
                reveal_duration_ms: 5_000,
            }),
        }
        .manage_capability(CONFIGURE),
    )
}

inventory::submit! { Contribution::new(EVENTS, SHIPMENT_SHIPPED, provenance!(), &EventType { version: 1 }) }
inventory::submit! { Contribution::new(EVENTS, RECEIPT_RECEIVED, provenance!(), &EventType { version: 1 }) }
inventory::submit! { Contribution::new(EVENTS, ORDER_CLOSED, provenance!(), &EventType { version: 1 }) }
inventory::submit! { Contribution::new(EVENTS, PACKING_COMPLETED, provenance!(), &EventType { version: 1 }) }

inventory::submit! {
    Contribution::new(
        PAGE_WRITES,
        PAGES,
        provenance!(),
        &PageWrites {
            service: PAGES,
            contracts: &[
                ("save_settings", crate::agent::CONFIGURE_KEY),
                ("save_order", crate::agent::CREATE),
                ("update_order", crate::agent::UPDATE),
                ("save_shipment", crate::agent::SHIP_OP),
                ("save_receipt", crate::agent::RECEIVE_OP),
                ("confirm", crate::agent::CANCEL),
                ("confirm", crate::agent::CLOSE),
                ("save_picking_settings", crate::agent::CONFIGURE_PICKING_LOC),
                ("save_picking_list", crate::agent::PICKING_CREATE),
                ("create_from_sales_order", crate::agent::PICKING_CREATE),
                (
                    "confirm_create_from_sales_order",
                    crate::agent::PICKING_CREATE,
                ),
                (
                    "confirm_create_from_sales_order",
                    crate::agent::CONFIGURE_PICKING_LOC,
                ),
                ("update_picking_list", crate::agent::PICKING_UPDATE),
                ("save_pick", crate::agent::PICKING_CONFIRM),
                ("confirm_cancel_picking", crate::agent::PICKING_CANCEL),
                ("save_packing_list", crate::agent::PACKING_CREATE),
                ("update_packing_list", crate::agent::PACKING_UPDATE),
                ("confirm_complete_packing", crate::agent::PACKING_COMPLETE),
                ("confirm_cancel_packing", crate::agent::PACKING_CANCEL),
            ],
            pending: Pending::None,
        },
    )
}

inventory::submit! {
    Contribution::new(
        ROUTES,
        "supply_chain/warehouse.orders",
        provenance!(),
        &Route {
            company_scope: CompanyScope::Tenant,
            method: Method::Get,
            path: ORDERS_PATH,
            service: PAGES,
            operation: "orders",
            access: Access::Capability(VIEW),
            framed: true,
        },
    )
}

inventory::submit! {
    Contribution::new(
        ROUTES,
        "supply_chain/warehouse.order",
        provenance!(),
        &Route {
            company_scope: CompanyScope::Tenant,
            method: Method::Get,
            path: ORDER_PATH,
            service: PAGES,
            operation: "order",
            access: Access::Capability(VIEW),
            framed: true,
        },
    )
}

bilibi_menu::contribute!(
    "supply_chain/warehouse",
    MenuItem::page(
        "supply_chain.transfer_orders",
        "Transfer orders",
        ORDERS_PATH
    )
    .under("supply_chain.warehouse")
    .requires(Requirement::Capability(VIEW))
    .order(28)
);

static TRANSFER_ORDER_GRID: GridContribution = GridContribution {
    tables: &[TableDecl::new(
        TRANSFER_ORDER_TABLE,
        "Transfer orders",
        VIEW,
        Source::company(
            "SELECT id, company_id, ('TO-' || transfer_number::text) AS label, \
             source_location_code, destination_location_code, in_transit_location_code, \
             status, updated_at, search_vector \
             FROM supply_chain_warehouse_transfer_orders \
             WHERE tenant_id=$1 AND company_id=$3 \
             AND ($2::bigint=0 OR company_id IN (\
               SELECT d.company_id FROM user_desks d \
               JOIN users u ON u.tenant_id=d.tenant_id AND u.id=d.user_id \
               WHERE d.tenant_id=$1 AND u.id=$2 AND u.kind='staff' AND u.deleted_at IS NULL\
             ))",
        ),
        "id",
        &[
            Field::new("id", "ID", FieldType::Integer).protected(),
            Field::new("company_id", "Company ID", FieldType::Integer).protected(),
            Field::new("label", "Number", FieldType::String).protected(),
            Field::new("source_location_code", "Source location", FieldType::String).protected(),
            Field::new(
                "destination_location_code",
                "Destination location",
                FieldType::String,
            )
            .protected(),
            Field::new(
                "in_transit_location_code",
                "In-transit location",
                FieldType::String,
            ),
            Field::new("status", "Status", FieldType::String).protected(),
            Field::new("updated_at", "Updated", FieldType::DateTime).protected(),
            Field::new("search_vector", "Search terms", FieldType::String).hidden(),
        ],
    )
    .label_field("label")
    .record_types(&[TRANSFER_ORDER_RECORD_KIND])
    .list_address(ORDERS_PATH)],
    record_fields: &[],
    links: &[],
};

bilibi_grid::contribute!(
    "supply_chain/warehouse",
    "supply_chain/warehouse.transfer_orders.grid",
    &TRANSFER_ORDER_GRID
);

static TRANSFER_ORDER_SEARCH: bilibi_search::Searchable =
    bilibi_search::Searchable::new(TRANSFER_ORDER_TABLE, "label", "search_vector", ORDER_PATH)
        .subtitle(&["source_location_code", "destination_location_code"])
        .state("status", &["cancelled", "closed", "received"])
        .updated("updated_at");

bilibi_search::contribute!(
    "supply_chain/warehouse",
    "supply_chain/warehouse.transfer_orders.search",
    &TRANSFER_ORDER_SEARCH
);

struct OrderRecordOwner;

impl bilibi_records::RecordOwner for OrderRecordOwner {
    fn authorize<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        id: &'a str,
    ) -> ProofFuture<'a, bilibi_records::Access> {
        Box::pin(async move {
            let Some(id) = id.parse::<i64>().ok().filter(|id| *id > 0) else {
                return Ok(bilibi_records::Access::NotFound);
            };
            let Some(row) = client
                .query_opt(
                    "SELECT company_id FROM supply_chain_warehouse_transfer_orders WHERE tenant_id=$1 AND id=$2",
                    &[&scope.tenant(), &id],
                )
                .await?
            else {
                return Ok(bilibi_records::Access::NotFound);
            };
            match crate::authorize(client, scope, row.get(0), VIEW).await {
                Ok(_) => Ok(bilibi_records::Access::Readable),
                Err(Error::Forbidden) => Ok(bilibi_records::Access::Forbidden),
                Err(Error::NotFound) => Ok(bilibi_records::Access::NotFound),
                Err(error) => Err(error),
            }
        })
    }

    fn authorize_many<'a>(
        &'a self,
        client: &'a dyn ReadClient,
        scope: &'a Scope,
        ids: &'a [String],
    ) -> ProofFuture<'a, BTreeSet<String>> {
        Box::pin(async move {
            let parsed: Vec<i64> = ids
                .iter()
                .filter_map(|id| id.parse::<i64>().ok().filter(|id| *id > 0))
                .collect();
            if parsed.is_empty() {
                return Ok(BTreeSet::new());
            }
            let rows = client
                .query(
                    "SELECT id, company_id FROM supply_chain_warehouse_transfer_orders \
                     WHERE tenant_id=$1 AND id = ANY($2)",
                    &[&scope.tenant(), &parsed],
                )
                .await?;
            let mut company_ok: std::collections::HashMap<i64, bool> =
                std::collections::HashMap::new();
            let mut allowed = BTreeSet::new();
            for row in rows {
                let id: i64 = row.get(0);
                let company_id: i64 = row.get(1);
                let ok = if let Some(&cached) = company_ok.get(&company_id) {
                    cached
                } else {
                    let decision = match crate::authorize(client, scope, company_id, VIEW).await {
                        Ok(()) => true,
                        Err(Error::Forbidden | Error::NotFound) => false,
                        Err(error) => return Err(error),
                    };
                    company_ok.insert(company_id, decision);
                    decision
                };
                if ok {
                    allowed.insert(id.to_string());
                }
            }
            Ok(allowed)
        })
    }
}

bilibi_records::declare!(
    "supply_chain/warehouse",
    bilibi_records::RecordKind::new(
        TRANSFER_ORDER_RECORD_KIND,
        TRANSFER_ORDER_TABLE,
        &OrderRecordOwner
    )
    .page(ORDER_PATH)
);
