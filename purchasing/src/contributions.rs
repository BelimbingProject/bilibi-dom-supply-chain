//! What Purchasing adds to the shared catalogs (Bilimbi
//! `Bilimbi.SupplyChain.Purchasing.Contributions`): the module descriptor
//! with its migrations and facade service, the capability vocabulary with its
//! role grants, and the Supply chain menu.
use crate::port::{OrderLinePort, ORDER_LINE};
use crate::{Purchasing, MODULE, SERVICE};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::MutationBoundary;
use bilibi_events::{EventType, Events, EVENTS};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{Access, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES},
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_ports::{Port, PORTS};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use std::sync::Arc;

// The Authz domain is "supply-chain": a capability segment may not carry an
// underscore, while the container ID and table prefix stay "supply_chain".
/// Reads orders, agreements and the rest of the purchasing portfolio.
pub const VIEW: &str = "supply-chain.purchasing.view";
/// Reads purchase requests. Without purchasing view this is personal work.
pub const VIEW_REQUESTS: &str = "supply-chain.purchasing.requests.view";
/// Maintains suppliers and their links to Core parties.
pub const MANAGE_SUPPLIERS: &str = "supply-chain.purchasing.suppliers.manage";
/// Opens cancellation. The order history determines who can confirm it.
pub const CANCEL_ORDERS: &str = "supply-chain.purchasing.orders.cancel";
/// Explicit exception for companies that confirm without Workflow.
pub const CONFIRM_DIRECT: &str = "supply-chain.purchasing.direct.approve";
/// Maintains tax codes, price agreements and forwarders.
pub const CONFIGURE: &str = "supply-chain.purchasing.configuration.manage";
/// Publishes and withdraws approval rules for requests, orders and returns.
pub const MANAGE_APPROVAL_RULES: &str = "supply-chain.purchasing.approval.manage";
/// Creates, submits and cancels purchase requests.
pub const MANAGE_REQUESTS: &str = "supply-chain.purchasing.requests.manage";
/// Decides a purchase request that is in Workflow approval.
pub const APPROVE_REQUESTS: &str = "supply-chain.purchasing.requests.approve";
/// Creates, submits, sends, amends, closes and (with [`CANCEL_ORDERS`]) cancels
/// unreviewed purchase orders.
pub const MANAGE_ORDERS: &str = "supply-chain.purchasing.orders.manage";
/// Decides a purchase order or purchase return that is in Workflow approval.
pub const APPROVE_ORDERS: &str = "supply-chain.purchasing.orders.approve";
/// Records or reverses goods received against a sent order; Receiving's seam.
pub const RECEIVE_ORDERS: &str = "supply-chain.purchasing.orders.receive";
/// Records an order that finished before the company started here. Nobody
/// approves it again, so this is never part of the everyday Staff role.
pub const RECORD_OPENING_ORDERS: &str = "supply-chain.purchasing.opening-orders.record";
/// A supplier's own portal: its open orders and its delivery notices.
pub const PORTAL_SUPPLIER_VIEW: &str = "supply-chain.purchasing.portal.supplier.view";
/// A supplier's own writes: notices and their delivery documents.
pub const PORTAL_SUPPLIER_MANAGE: &str = "supply-chain.purchasing.portal.supplier.manage";
/// A forwarder's own portal: its assigned notices and freight bills.
pub const PORTAL_FORWARDER_VIEW: &str = "supply-chain.purchasing.portal.forwarder.view";
/// A forwarder's own writes: freight bills.
pub const PORTAL_FORWARDER_MANAGE: &str = "supply-chain.purchasing.portal.forwarder.manage";
/// The buying work: the supplier list, requests, orders and their follow-up.
/// The Buyer job and the Platform's Supply chain role both hold exactly this
/// from Purchasing, so they cannot drift apart.
const BUYING: [&str; 6] = [
    VIEW,
    VIEW_REQUESTS,
    MANAGE_SUPPLIERS,
    MANAGE_ORDERS,
    CANCEL_ORDERS,
    crate::follow_up::MANAGE,
];
/// All non-portal Purchasing capabilities granted to the Tenant Owner role.
pub const CAPABILITIES: [&str; 14] = [
    VIEW_REQUESTS,
    MANAGE_SUPPLIERS,
    CANCEL_ORDERS,
    CONFIRM_DIRECT,
    crate::follow_up::MANAGE,
    VIEW,
    CONFIGURE,
    MANAGE_APPROVAL_RULES,
    MANAGE_REQUESTS,
    APPROVE_REQUESTS,
    MANAGE_ORDERS,
    APPROVE_ORDERS,
    RECEIVE_ORDERS,
    RECORD_OPENING_ORDERS,
];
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
        dependencies: &["base/mail","base/queue","base/templates","base/party_ids","base/records","base/watchers","base/grid","core/activity","base/agent_api", "base/authz", "base/custom_fields", "base/database", "base/datetime", "base/events", "base/locale", "base/menu", "base/media", "base/notifications", "base/ports", "base/principal_directory", "base/search", "base/tenancy", "base/ui", "base/workflow", "core/company", "core/currency", "core/party", "core/user"],
        migrations: &[


            (
                "supply-chain-purchasing-001-suppliers-tax-codes",
                include_str!("../migrations/001-suppliers-tax-codes.sql"),
            ),
            (
                "supply-chain-purchasing-002-requests-orders",
                include_str!("../migrations/002-requests-orders.sql"),
            ),
        ("supply-chain-purchasing-003-rule-revision", include_str!("../migrations/003-rule-revision.sql")),
        ("supply-chain-purchasing-004-agreements-returns-fields", include_str!("../migrations/004-agreements-returns-fields.sql")),
        ("supply-chain-purchasing-005-supplier-party", include_str!("../migrations/005-supplier-party.sql")),
        ("supply-chain-purchasing-006-request-approval-and-landed-inputs", include_str!("../migrations/006-request-approval-and-landed-inputs.sql")),
        ("supply-chain-purchasing-007-order-snapshot-seq", include_str!("../migrations/007-order-snapshot-seq.sql")),
        ("supply-chain-purchasing-008-delivery-portal", include_str!("../migrations/008-delivery-portal.sql")),
        ("supply-chain-purchasing-009-price-agreement-max-quantity", include_str!("../migrations/009-price-agreement-max-quantity.sql")),
        ("supply-chain-purchasing-010-kept-money", include_str!("../migrations/010-kept-money.sql")),
        ("supply-chain-purchasing-011-price-agreement-item-ref-ci", include_str!("../migrations/011-price-agreement-item-ref-ci.sql")),
        ("supply-chain-purchasing-012-opening-orders", include_str!("../migrations/012-opening-orders.sql")),
        ("supply-chain-purchasing-013-already-billed-quantity", include_str!("../migrations/013-already-billed-quantity.sql")),
        ("supply-chain-purchasing-014-delivery-notice-documents", include_str!("../migrations/014-delivery-notice-documents.sql")),
        ("supply-chain-purchasing-015-delivery-notice-line-versions", include_str!("../migrations/015-delivery-notice-line-versions.sql")),
        ("supply-chain-purchasing-016-order-workflow-approval", include_str!("../migrations/016-order-workflow-approval.sql")),
        ("supply-chain-purchasing-017-request-workflow-approval", include_str!("../migrations/017-request-workflow-approval.sql")),
        ("supply-chain-purchasing-018-return-workflow-approval", include_str!("../migrations/018-return-workflow-approval.sql")),
        ("supply-chain-purchasing-019-order-emails",include_str!("../migrations/019-order-emails.sql")),
        ("supply-chain-purchasing-020-order-line-dates",include_str!("../migrations/020-order-line-dates.sql")),
        ("supply-chain-purchasing-021-request-attachments",include_str!("../migrations/021-request-attachments.sql")),
        ("supply-chain-purchasing-022-order-delivery",include_str!("../migrations/022-order-delivery.sql")),
        ("supply-chain-purchasing-023-reduce-excess-receipts",include_str!("../migrations/023-reduce-excess-receipts.sql")),
        ("supply-chain-purchasing-024-item-ref-lookup",include_str!("../migrations/024-item-ref-lookup.sql")),
        ("supply-chain-purchasing-025-delivery-notice-receipts",include_str!("../migrations/025-delivery-notice-receipts.sql")),
],
        services: &[
            Service {
                id: crate::order_email::HANDLER,
                factory: |services| {
                    let delivery=Arc::new(crate::order_email::Delivery{
                        queue:services.get(bilibi_queue::SERVICE)?,
                        mailer:services.get(bilibi_mail::SERVICE)?,
                        templates:services.get(bilibi_templates::SERVICE)?,
                        events:services.get(bilibi_events::SERVICE)?,
                        authentication:services.get("base/tenancy.authentication")?,
                    });
                    crate::order_email::DELIVERY.set(delivery.clone()).map_err(|_|bilibi_module_registry::RegistryError::Service("duplicate order email binding".into()))?;
                    Ok(Arc::new(bilibi_queue::HandlerService(delivery)))
                }
            },
            Service {
                id: SERVICE,
                factory: |services| {
                    let events = services.get::<Events>(bilibi_events::SERVICE)?;
                    let parties = services.get::<bilibi_tenancy::PartyProofs>("base/tenancy.parties")?;
                    let media = services.get::<bilibi_media::Media>(bilibi_media::SERVICE)?;
                    crate::agent_operations::bind(events.clone(), parties.clone(), media.clone())?;
                    crate::custom::bind(services.get(bilibi_custom_fields::SERVICE)?)?;
                    let workflow = services.get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?;
                    let authentication = services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
                    crate::request_approval::bind(
                        workflow.clone(),
                        services.get(bilibi_currency::SERVICE)?,
                        authentication.clone(),
                        services.get("base/principal_directory.directory")?,
                    )?;
                    crate::order_approval::bind(
                        workflow.clone(),
                        events.clone(),
                        authentication.clone(),
                        services.get("base/principal_directory.directory")?,
                    )?;
                    crate::return_approval::bind(
                        workflow,
                        events.clone(),
                        authentication.clone(),
                    )?;
                    crate::approvals::bind(
                        authentication,
                        services.get("base/notifications.sink")?,
                    )?;
                    Ok(Arc::new(Purchasing::new(
                        services.get::<MutationBoundary>("base/database.mutations")?,
                        events,
                        parties,
                        services.get("base/tenancy.authentication")?,
                        services.get("base/notifications.sink")?,
                        media,
                    )))
                },
            },
            crate::web::delivery_documents::DOWNLOAD_SERVICE,
            Service {
                id: PAGES,
                factory: |services| {
                    crate::custom::bind(services.get(bilibi_custom_fields::SERVICE)?)?;
                    let purchasing = Purchasing::new(
                        services.get::<MutationBoundary>("base/database.mutations")?,
                        services.get::<Events>(bilibi_events::SERVICE)?,
                        services.get::<bilibi_tenancy::PartyProofs>("base/tenancy.parties")?,
                        services.get("base/tenancy.authentication")?,
                        services.get("base/notifications.sink")?,
                        services.get(bilibi_media::SERVICE)?,
                    );
                    Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(Arc::new(
                        crate::web::Pages::new(
                            purchasing,
                            services.get::<bilibi_datetime::DisplayPolicy>("base/datetime.display")?,
                            services.get::<bilibi_locale::Locales>("base/locale.locales")?,
                            services.get(bilibi_agent_api::page::SERVICE)?,
                            services.get("base/principal_directory.directory")?,
                        )
                            .with_panels(crate::web::record_panels()?),
                    ))))
                },
            },
            Service {
                id: PORTAL_PAGES,
                factory: |services| {
                    let purchasing = Purchasing::new(
                        services.get::<MutationBoundary>("base/database.mutations")?,
                        services.get::<Events>(bilibi_events::SERVICE)?,
                        services.get::<bilibi_tenancy::PartyProofs>("base/tenancy.parties")?,
                        services.get("base/tenancy.authentication")?,
                        services.get("base/notifications.sink")?,
                        services.get(bilibi_media::SERVICE)?,
                    );
                    Ok(Arc::new(PageService::<bilibi_tenancy::PortalScope, bilibi_database::Error>(Arc::new(
                        crate::web::portal::PortalPages::new(
                            purchasing,
                            services.get::<bilibi_datetime::DisplayPolicy>("base/datetime.display")?,
                        ),
                    ))))
                },
            },
        ],
    }
}

// Bilibi merges verbs across modules, so `approve`, `receive` and `record` are declared
// here beside Base's own; only a duplicate capability key would fail boot.
inventory::submit! {
    Contribution::new(VOCABULARY, "supply_chain/purchasing.vocabulary", provenance!(), &VocabularyContribution {
        domains: &["supply-chain"],
        verbs: &["cancel", "approve", "receive", "record"],
        capabilities: &[C::company(crate::follow_up::MANAGE),
            C::company(VIEW_REQUESTS), C::company(MANAGE_SUPPLIERS), C::company(CANCEL_ORDERS), C::company(CONFIRM_DIRECT),
            C::company(VIEW), C::company(CONFIGURE), C::company(MANAGE_REQUESTS), C::company(APPROVE_REQUESTS),
            C::company(MANAGE_ORDERS), C::company(APPROVE_ORDERS), C::company(RECEIVE_ORDERS),
            C::company(RECORD_OPENING_ORDERS), C::company(MANAGE_APPROVAL_RULES),
            C::portal(PORTAL_SUPPLIER_VIEW), C::portal(PORTAL_SUPPLIER_MANAGE),
            C::portal(PORTAL_FORWARDER_VIEW), C::portal(PORTAL_FORWARDER_MANAGE),
        ],
        roles: &[RoleDefinition {
            code: "tenant_owner",
            name: "Tenant Owner",
            description: "Contributed system role; reconciled explicitly",
            grant_all: false,
            capabilities: &CAPABILITIES,
        }, RoleDefinition::extension("tenant_admin", &[MANAGE_APPROVAL_RULES, "workflow.approvals.view"]),
        RoleDefinition {
            code: "purchase_requester", name: "Purchase requester",
            description: "Prepare and submit personal purchase requests.",
            grant_all: false, capabilities: &[VIEW_REQUESTS, MANAGE_REQUESTS],
        },
        RoleDefinition {
            code: "purchasing_buyer", name: "Buyer",
            description: "Maintain suppliers, turn requests into orders and follow up deliveries. Adding a supplier or forwarder company needs the Supply chain role.",
            grant_all: false,
            capabilities: &BUYING,
        },
        // The Platform's built-in role (it edits vendors) plus the buying work.
        RoleDefinition::extension(bilibi_company::SUPPLY_CHAIN_ROLE, &BUYING),
        RoleDefinition {
            code: "purchasing_approver", name: "Purchasing approver",
            description: "Decide purchase requests, orders and returns and cancel reviewed orders.",
            grant_all: false,
            capabilities: &[VIEW, VIEW_REQUESTS, APPROVE_REQUESTS, APPROVE_ORDERS, CANCEL_ORDERS],
        },
        RoleDefinition::extension("warehouse", &[RECEIVE_ORDERS]),
        RoleDefinition {
            code: "supplier_portal",
            name: "Supplier portal",
            description: "A supplier's customer account: its own open purchase orders and delivery notices",
            grant_all: false,
            capabilities: &[PORTAL_SUPPLIER_VIEW, PORTAL_SUPPLIER_MANAGE],
        },
        RoleDefinition {
            code: "forwarder_portal",
            name: "Forwarder portal",
            description: "A freight forwarder's customer account: its assigned shipments and freight bills",
            grant_all: false,
            capabilities: &[PORTAL_FORWARDER_VIEW, PORTAL_FORWARDER_MANAGE],
        }],
        system_principals: &[],
    })
}

// Ordinary business jobs only, so an administrator may maintain their holders'
// accounts. Tenant Owner, Tenant Admin, Purchasing approver and the portal
// roles stay unmarked: they approve, administer or serve outside accounts.
inventory::submit! {
    Contribution::new(bilibi_authz::ORDINARY_JOBS, "supply_chain/purchasing.vocabulary", provenance!(),
        &bilibi_authz::OrdinaryJobs(&["purchase_requester", "purchasing_buyer", bilibi_company::SUPPLY_CHAIN_ROLE, "warehouse"]))
}

// Bilimbi's `OrderSource` seam: a module that may run without Supply Chain
// reads one order line through `base/ports` (contract in README.md).
inventory::submit! {
    Contribution::new(PORTS, ORDER_LINE, provenance!(), &Port { provider: &OrderLinePort })
}

inventory::submit! {
    Contribution::new(EVENTS, crate::order_events::APPROVED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::order_events::AMENDED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::order_events::STATUS_CHANGED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::order_events::GOODS_RETURNED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::party_sync::SUPPLIER_REGISTERED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::supplier_events::DEACTIVATED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::supplier_events::REACTIVATED, provenance!(), &EventType { version: 1 })
}
inventory::submit! {
    Contribution::new(EVENTS, crate::delivery_events::SUBMITTED, provenance!(), &EventType { version: 1 })
}

/// The registry service ID of the module's pages.
pub(crate) const PAGES: &str = "supply_chain/purchasing.pages";
/// The supplier and forwarder portal pages.
pub(crate) const PORTAL_PAGES: &str = "supply_chain/purchasing.portal_pages";
/// The page paths, Bilimbi's `priv/web_routes.exs` verbatim.
pub(crate) const SUPPLIERS_PATH: &str = "/supply-chain/suppliers";
pub(crate) const ORDERS_PATH: &str = "/supply-chain/purchase-orders";
pub(crate) const REQUESTS_PATH: &str = "/supply-chain/purchase-requests";
pub(crate) const PRICES_PATH: &str = "/supply-chain/price-agreements";
pub(crate) const RETURNS_PATH: &str = "/supply-chain/purchase-returns";
pub(crate) const DELIVERIES_PATH: &str = "/supply-chain/delivery-notices";
pub(crate) const PORTAL_ORDERS_PATH: &str = "/portal/supply-chain/orders";
pub(crate) const PORTAL_ORDER_PATH: &str = "/portal/supply-chain/orders/{id}";
pub(crate) const PORTAL_NOTICE_PATH: &str = "/portal/supply-chain/notices/{id}";
pub(crate) const PORTAL_BILLS_PATH: &str = "/portal/supply-chain/freight-bills";

// Each write-shaped event names the operation the page and AI Connect share.
// Grid, dialog and column events write nothing, so they are not listed.
inventory::submit! {
    Contribution::new(PAGE_WRITES, PAGES, provenance!(), &PageWrites {
        service: PAGES,
        contracts: &[
            ("supplier_email", crate::agent_operations::suppliers::UPDATE),
            ("transition", crate::agent_operations::email::KEY),
            ("transition", crate::agent_operations::orders::SUBMIT),
            ("save_supplier", crate::agent_operations::suppliers::CREATE),
            ("toggle_supplier", crate::agent_operations::suppliers::UPDATE),
            ("save_link", crate::agent_operations::suppliers::UPDATE),
            ("save_tax_code", crate::agent_operations::suppliers::TAX_CREATE),
            ("toggle_tax_code", crate::agent_operations::suppliers::TAX_UPDATE),
            ("save_request", crate::agent_operations::requests::CREATE),
            ("update_request", crate::agent_operations::requests::UPDATE),
            ("attach_files", crate::agent_operations::requests::ATTACH_FILES),
            ("confirm", crate::agent_operations::requests::SUBMIT),
            ("confirm", crate::agent_operations::requests::CANCEL),
            ("confirm", crate::agent_operations::orders::SUBMIT),
            ("confirm", crate::agent_operations::orders::SEND),
            ("confirm", crate::agent_operations::email::KEY),
            ("confirm", crate::agent_operations::orders::CLOSE),
            ("confirm", crate::agent_operations::orders::CANCEL),
            ("create_order", crate::agent_operations::orders::CREATE_FROM_REQUEST),
            ("save_order", crate::agent_operations::orders::CREATE),
            ("edit_save", crate::agent_operations::orders::UPDATE),
            ("amend_review", crate::agent_operations::AMEND),
            ("amend_commit", crate::agent_operations::AMEND),
            ("save_agreement", crate::agent_contracts::PRICE_SAVE),
            ("toggle_agreement", crate::agent_contracts::PRICE_SAVE),
            ("save_return", crate::agent_contracts::RETURN_SAVE),
            ("submit_return", crate::agent_contracts::RETURN_SUBMIT),
            ("cancel_return", crate::agent_contracts::RETURN_CANCEL),
        ],
        pending: Pending::Temporary {
            events: &[
                "save_forwarder", "toggle_forwarder", "assign_forwarder",
                "accept_notice", "reject_notice", "accept_bill", "reject_bill",
                "confirm_decision",
            ],
            reason: "The delivery portal's writes have no AI Connect contract yet",
            issue: "https://github.com/BelimbingProject/bilibi/issues/1011",
        },
    })
}
// The portal's own writes. A customer session is never an agent, so these
// events stay with the customer until a portal operation contract exists.
inventory::submit! {
    Contribution::new(PAGE_WRITES, PORTAL_PAGES, provenance!(), &PageWrites {
        service: PORTAL_PAGES,
        contracts: &[],
        pending: Pending::Temporary {
            events: &[
                "create_notice", "save_notice", "confirm_submit", "cancel_notice",
                "upload_document", "create_bill", "update_bill",
            ],
            reason: "The delivery portal's writes have no AI Connect contract yet",
            issue: "https://github.com/BelimbingProject/bilibi/issues/1011",
        },
    })
}

inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.suppliers", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: SUPPLIERS_PATH, service: PAGES, operation: "suppliers",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.requests", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: REQUESTS_PATH, service: PAGES, operation: "requests",
        access: Access::Capability(VIEW_REQUESTS), framed: true,
    })
}

// The Supply chain root stays hidden until an account may see a child.
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::container("supply_chain", "Supply chain")
        .icon("clipboard-document-list")
        .order(55)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::container("supply_chain.warehouse", "Warehouse").under("supply_chain")
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page(
        "supply_chain.purchase_requests",
        "Purchase requests",
        REQUESTS_PATH
    )
    .company_scoped()
    .under("supply_chain")
    .requires(Requirement::Capability(VIEW_REQUESTS))
    .order(10)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page(
        "supply_chain.purchase_orders",
        "Purchase orders",
        "/supply-chain/purchase-orders"
    )
    .under("supply_chain")
    .requires(Requirement::Capability(VIEW))
    .order(20)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page(
        "supply_chain.price_agreements",
        "Price agreements",
        PRICES_PATH
    )
    .company_scoped()
    .under("supply_chain")
    .requires(Requirement::Capability(VIEW))
    .order(25)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page(
        "supply_chain.purchase_returns",
        "Purchase returns",
        RETURNS_PATH
    )
    .company_scoped()
    .under("supply_chain")
    .requires(Requirement::Capability(VIEW))
    .order(27)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page("supply_chain.suppliers", "Suppliers", SUPPLIERS_PATH)
        .company_scoped()
        .under("supply_chain")
        .requires(Requirement::Capability(VIEW))
        .order(30)
);

inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.orders", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: ORDERS_PATH, service: PAGES, operation: "orders",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.order", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: "/supply-chain/purchase-orders/{id}", service: PAGES, operation: "order",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.request", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: "/supply-chain/purchase-requests/{id}", service: PAGES, operation: "request",
        access: Access::Capability(VIEW_REQUESTS), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.prices", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: PRICES_PATH, service: PAGES, operation: "prices",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.returns", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: RETURNS_PATH, service: PAGES, operation: "returns",
        access: Access::Capability(VIEW), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.return", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: "/supply-chain/purchase-returns/{id}", service: PAGES, operation: "return",
        access: Access::Capability(VIEW), framed: true,
    })
}

inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.deliveries", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
        method: Method::Get, path: DELIVERIES_PATH, service: PAGES, operation: "deliveries",
        access: Access::Capability(VIEW), framed: true,
    })
}
// One notice at its own address, which a notification or another module's
// card links to. The receiving team opens it without the purchasing view;
// every section and write on the page still asks for its own capability.
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.delivery", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: "/supply-chain/delivery-notices/{id}", service: PAGES, operation: "delivery",
        access: Access::AnyOf(&[VIEW, RECEIVE_ORDERS]), framed: true,
    })
}
// The supplier's and forwarder's own portal pages. Each route asks for a
// portal capability only; a staff capability can never open one.
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.portal-orders", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: PORTAL_ORDERS_PATH, service: PORTAL_PAGES, operation: "orders",
        access: Access::Portal(PORTAL_SUPPLIER_VIEW), framed: false,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.portal-order", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: PORTAL_ORDER_PATH, service: PORTAL_PAGES, operation: "order",
        access: Access::Portal(PORTAL_SUPPLIER_VIEW), framed: false,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.portal-notice", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: PORTAL_NOTICE_PATH, service: PORTAL_PAGES, operation: "notice",
        access: Access::Portal(PORTAL_SUPPLIER_VIEW), framed: false,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "supply_chain/purchasing.portal-bills", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: PORTAL_BILLS_PATH, service: PORTAL_PAGES, operation: "bills",
        access: Access::Portal(PORTAL_FORWARDER_VIEW), framed: false,
    })
}

bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page(
        "supply_chain.deliveries",
        "Delivery notices",
        DELIVERIES_PATH
    )
    .company_scoped()
    .under("supply_chain")
    .requires(Requirement::Capability(VIEW))
    .order(70)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page(
        "portal.supplier_orders",
        "Purchase orders",
        PORTAL_ORDERS_PATH
    )
    .under(bilibi_menu::PORTAL_ROOT)
    .icon("clipboard-document-list")
    .requires(Requirement::Capability(PORTAL_SUPPLIER_VIEW))
    .order(100)
);
bilibi_menu::contribute!(
    "supply_chain/purchasing",
    MenuItem::page("portal.forwarder_bills", "Freight bills", PORTAL_BILLS_PATH)
        .under(bilibi_menu::PORTAL_ROOT)
        .icon("truck")
        .requires(Requirement::Capability(PORTAL_FORWARDER_VIEW))
        .order(100)
);
