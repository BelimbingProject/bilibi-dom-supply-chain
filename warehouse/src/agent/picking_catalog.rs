//! Agent operation definitions for outbound picking lists and packing lists.
use super::{packing_writes, picking_reads, picking_writes, support};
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
        picking_reads::PICKING_LISTS,
        "List picking lists",
        "List a company's outbound warehouse picking lists and line summaries.",
        &["warehouse", "picking", "outbound"],
        crate::VIEW,
        picking_reads::picking_list_schema,
        &picking_reads::PICKING_LIST_LIST
    ),
    read_op!(
        picking_reads::PICKING_LIST,
        "Open a picking list",
        "Read a picking list, its sequenced lines, confirmed lot allocations and history.",
        &["warehouse", "picking", "lot", "bin"],
        crate::VIEW,
        picking_reads::record_get_schema,
        &picking_reads::PICKING_LIST_READ
    ),
    read_op!(
        picking_reads::SALES_ORDERS,
        "List confirmed sales orders for picking",
        "List confirmed Commerce sales orders received by Warehouse and their open unpicked quantities.",
        &["warehouse", "picking", "sales order"],
        crate::VIEW,
        picking_reads::sales_order_list_schema,
        &picking_reads::SALES_ORDER_LIST
    ),
    read_op!(
        picking_reads::PICKING_LOCATION,
        "Read default picking location",
        "Read a company's default outbound picking warehouse location setting.",
        &["warehouse", "picking", "settings"],
        crate::VIEW,
        picking_reads::company_only_schema,
        &picking_reads::PICKING_LOCATION_READ
    ),
    read_op!(
        picking_reads::PACKING_LISTS,
        "List packing lists",
        "List a company's outbound warehouse packing lists and package counts.",
        &["warehouse", "packing", "packages"],
        crate::VIEW,
        picking_reads::packing_list_schema,
        &picking_reads::PACKING_LIST_LIST
    ),
    read_op!(
        picking_reads::PACKING_LIST,
        "Open a packing list",
        "Read a packing list, its packages, weights, dimensions, packed lot lines and history.",
        &["warehouse", "packing", "package", "lot"],
        crate::VIEW,
        picking_reads::record_get_schema,
        &picking_reads::PACKING_LIST_READ
    ),
    op!(
        picking_writes::CONFIGURE_PICKING_LOC,
        "Configure default picking location",
        "Set or clear a company's default outbound picking warehouse location code.",
        &["warehouse", "picking", "settings"],
        crate::CONFIGURE,
        picking_writes::configure_schema,
        &picking_writes::CONFIGURE_PICKING_LOC_HANDLER
    ),
    op!(
        picking_writes::PICKING_CREATE,
        "Create picking list",
        "Create a draft outbound picking list from a confirmed sales order or explicit lines.",
        &["warehouse", "picking", "create"],
        crate::PICKING_MANAGE,
        picking_writes::create_schema,
        &picking_writes::CREATE_PICKING_HANDLER
    ),
    op!(
        picking_writes::PICKING_UPDATE,
        "Edit draft picking list",
        "Update a draft picking list's warehouse location, reference, notes or lines.",
        &["warehouse", "picking", "edit"],
        crate::PICKING_MANAGE,
        picking_writes::update_schema,
        &picking_writes::UPDATE_PICKING_HANDLER
    ),
    op!(
        picking_writes::PICKING_CONFIRM,
        "Confirm pick quantities and lots",
        "Record partial or full picked quantities with lot allocations and optional short-pick reasons.",
        &["warehouse", "picking", "lot", "short pick"],
        crate::PICK,
        picking_writes::confirm_pick_schema,
        &picking_writes::CONFIRM_PICK_HANDLER
    ),
    op!(
        picking_writes::PICKING_CANCEL,
        "Cancel picking list",
        "Cancel a picking list with a reason when no active packing lists exist.",
        &["warehouse", "picking", "cancel"],
        crate::PICKING_MANAGE,
        picking_writes::cancel_schema,
        &picking_writes::CANCEL_PICKING_HANDLER
    ),
    op!(
        packing_writes::PACKING_CREATE,
        "Create packing list",
        "Create a draft packing list grouping picked lot allocations into numbered packages.",
        &["warehouse", "packing", "package"],
        crate::PICKING_MANAGE,
        packing_writes::create_schema,
        &packing_writes::CREATE_PACKING_HANDLER
    ),
    op!(
        packing_writes::PACKING_UPDATE,
        "Edit draft packing list",
        "Update a draft packing list's ship-to address, notes or package contents.",
        &["warehouse", "packing", "edit"],
        crate::PICKING_MANAGE,
        packing_writes::update_schema,
        &packing_writes::UPDATE_PACKING_HANDLER
    ),
    op!(
        packing_writes::PACKING_COMPLETE,
        "Complete packing list",
        "Finalize a draft packing list and emit the durable packing_completed v1 event.",
        &["warehouse", "packing", "complete"],
        crate::PACK,
        packing_writes::complete_schema,
        &packing_writes::COMPLETE_PACKING_HANDLER
    ),
    op!(
        packing_writes::PACKING_CANCEL,
        "Cancel draft packing list",
        "Cancel a draft packing list with a reason and release its packed allocation quantities.",
        &["warehouse", "packing", "cancel"],
        crate::PICKING_MANAGE,
        packing_writes::cancel_schema,
        &packing_writes::CANCEL_PACKING_HANDLER
    ),
];

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "supply_chain/warehouse.picking_packing_operations",
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Definitions {
            operations: OPERATIONS,
            guides: &[],
        },
    )
}
