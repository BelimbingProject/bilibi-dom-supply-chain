//! Warehouse agent operations and guide shared by pages and AI Connect.
use super::{reads, support, writes};
use crate::MODULE;
use bilibi_agent_api::{Channels, Definitions, Handler, Operation, DEFINITIONS};
use bilibi_module_registry::{Contribution, Provenance};

macro_rules! read_op {
    ($key:expr, $title:literal, $summary:literal, $words:expr, $capability:expr, $input:expr, $handler:expr) => {
        Operation {
            key: $key,
            title: $title,
            summary: $summary,
            keywords: $words,
            capability: $capability,
            input: $input,
            output: support::record_output,
            handler: Handler::Read($handler),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

macro_rules! op {
    ($key:expr, $title:literal, $summary:literal, $words:expr, $capability:expr, $input:expr, $handler:expr) => {
        Operation {
            key: $key,
            title: $title,
            summary: $summary,
            keywords: $words,
            capability: $capability,
            input: $input,
            output: support::record_output,
            handler: Handler::SafeWrite($handler),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

static OPERATIONS: &[Operation] = &[
    read_op!(
        reads::ORDERS,
        "List transfer orders",
        "List a company's two-step warehouse transfer orders and line summaries.",
        &["warehouse", "transfer", "in-transit"],
        crate::VIEW,
        reads::list_schema,
        &reads::ORDER_LIST
    ),
    read_op!(
        reads::ORDER,
        "Open a transfer order",
        "Read a transfer order, its lines, shipments with lot allocations, receipts and history.",
        &["warehouse", "transfer", "shipment", "receipt", "lot"],
        crate::VIEW,
        reads::order_schema,
        &reads::ORDER_READ
    ),
    read_op!(
        reads::IN_TRANSIT,
        "List in-transit stock",
        "List open shipment lines and lot quantities currently in transit between locations.",
        &["warehouse", "transfer", "in-transit", "lot"],
        crate::VIEW,
        reads::in_transit_schema,
        &reads::IN_TRANSIT_LIST
    ),
    read_op!(
        reads::SETTINGS,
        "Read default in-transit location",
        "Read the company's default in-transit location code for transfer orders.",
        &["warehouse", "in-transit", "location"],
        crate::VIEW,
        reads::settings_schema,
        &reads::SETTINGS_READ
    ),
    op!(
        writes::CONFIGURE_KEY,
        "Set default in-transit location",
        "Configure or clear the company's default in-transit location code.",
        &["warehouse", "in-transit", "location"],
        crate::CONFIGURE,
        writes::configure_schema,
        &writes::CONFIGURE_OP
    ),
    op!(
        writes::CREATE,
        "Create a transfer order",
        "Create a draft two-step transfer order between two distinct locations.",
        &["warehouse", "transfer", "draft", "move stock to another warehouse"],
        crate::MANAGE,
        writes::create_schema,
        &writes::CREATE_OP
    ),
    op!(
        writes::UPDATE,
        "Update a draft transfer order",
        "Update header fields or replace lines on a draft transfer order.",
        &["warehouse", "transfer", "draft"],
        crate::MANAGE,
        writes::update_schema,
        &writes::UPDATE_OP
    ),
    op!(
        writes::CANCEL,
        "Cancel a draft transfer order",
        "Cancel an unshipped draft transfer order with a required reason.",
        &["warehouse", "transfer", "cancel"],
        crate::MANAGE,
        writes::reason_schema,
        &writes::CANCEL_OP
    ),
    op!(
        writes::SHIP_OP,
        "Ship a transfer order",
        "Record a full or partial shipment from the source location into the in-transit location, with optional lot allocations.",
        &["warehouse", "transfer", "ship", "lot", "in-transit"],
        crate::SHIP,
        writes::ship_schema,
        &writes::SHIP_HANDLER
    ),
    op!(
        writes::RECEIVE_OP,
        "Receive a transfer order",
        "Record a full or partial receipt from the in-transit location into the destination, referencing shipped lines.",
        &["warehouse", "transfer", "receive", "lot", "in-transit"],
        crate::RECEIVE,
        writes::receive_schema,
        &writes::RECEIVE_HANDLER
    ),
    op!(
        writes::CLOSE,
        "Close a transfer order",
        "Close an open shipped transfer order with a reason, posting any remaining in-transit quantity as transit variance.",
        &["warehouse", "transfer", "close", "variance"],
        crate::MANAGE,
        writes::reason_schema,
        &writes::CLOSE_OP
    ),
];

static GUIDES: &[bilibi_agent_api::Guide] = &[bilibi_agent_api::Guide {
    key: "supply_chain.warehouse.writes",
    title: "Warehouse two-step transfer orders",
    summary: "Transfer orders move goods from a source location through an in-transit location to a destination with per-shipment lot traceability.",
    keywords: &[
        "warehouse",
        "transfer",
        "in-transit",
        "lot",
        "shipment",
        "receipt",
    ],
    capability: crate::VIEW,
    body: "Use supply_chain.warehouse.transfer_order operations for inter-warehouse or multi-step moves where goods sit in transit between shipping and receiving. For instant point-to-point moves inside one plant or warehouse, keep using Factory Inventory's factory.inventory.transfer.record. Create a draft transfer order with source_location_code, destination_location_code, an optional in_transit_location_code override (otherwise the company's configured default in-transit location is used on first shipment), and lines naming item_ref, unit and ordered_quantity. Ship one or more partial shipments with supply_chain.warehouse.transfer_order.ship, allocating optional lot_code and quantity per transfer_order_line_id. Receive one or more partial receipts with supply_chain.warehouse.transfer_order.receive referencing each open shipment_line_id so lot traceability is preserved through in transit. Use expected_revision from the order's current revision on update, ship, receive, cancel and close. Cancelling is allowed only while draft. Closing a shipped order stops further shipping or receiving and posts any unreceived in-transit quantity as transit variance with a required reason so nothing remains stranded in transit.",
}];

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "supply_chain/warehouse.writes",
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Definitions {
            operations: OPERATIONS,
            guides: GUIDES,
        },
    )
}
