//! Receiving writes the pages and AI Connect share.
use super::{landed_costs, reads, support, writes};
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
        reads::RECEIPTS,
        "List goods receipts",
        "List this company's goods receipts and their lines.",
        &["receipt", "receiving"],
        crate::VIEW,
        reads::list_schema,
        &reads::RECEIPT_LIST
    ),
    read_op!(
        reads::RECEIPT,
        "Open a goods receipt",
        "Read the receipt, its lines, history and reversal links.",
        &["receipt", "receiving", "history"],
        crate::VIEW,
        reads::receipt_schema,
        &reads::RECEIPT_READ
    ),
    read_op!(
        reads::SETTINGS,
        "Read over-receipt tolerance",
        "Read the tolerance the Goods receipts page shows.",
        &["receipt", "tolerance"],
        crate::VIEW,
        reads::settings_schema,
        &reads::SETTINGS_READ
    ),
    op!(
        writes::CONFIGURE_KEY,
        "Set over-receipt tolerance",
        "Append the company's over-receipt tolerance.",
        &["receipt", "tolerance"],
        crate::CONFIGURE,
        writes::configure_schema,
        &writes::CONFIGURE_OP
    ),
    op!(
        writes::CREATE,
        "Save a goods receipt",
        "Save a draft goods receipt against a sent order.",
        &["receipt", "receiving"],
        crate::MANAGE_RECEIPTS,
        writes::create_schema,
        &writes::CREATE_OP
    ),
    op!(
        writes::RECORD_OPENING_KEY,
        "Record an opening receipt",
        "Record goods received before the company started here. The order counts them as received and stock does not change.",
        &["receipt", "receiving", "opening", "migration"],
        crate::RECORD_OPENING,
        writes::opening_schema,
        &writes::RECORD_OPENING_OP
    ),
    op!(
        writes::POST,
        "Post a goods receipt",
        "Post a draft goods receipt and update the order.",
        &["receipt", "receiving"],
        crate::POST_RECEIPTS,
        writes::post_schema,
        &writes::POST_OP
    ),
    op!(
        writes::CANCEL,
        "Cancel a goods receipt",
        "Cancel a draft goods receipt.",
        &["receipt", "receiving"],
        crate::MANAGE_RECEIPTS,
        writes::cancel_schema,
        &writes::CANCEL_OP
    ),
    op!(
        writes::REVERSE,
        "Reverse a goods receipt",
        "Reverse a posted goods receipt.",
        &["receipt", "receiving"],
        crate::POST_RECEIPTS,
        writes::reverse_schema,
        &writes::REVERSE_OP
    ),
    read_op!(
        landed_costs::LIST,
        "List landed costs",
        "List this company's landed cost allocations.",
        &["landed cost", "freight", "receiving"],
        crate::VIEW,
        landed_costs::list_schema,
        &landed_costs::LANDED_COST_LIST
    ),
    read_op!(
        landed_costs::GET,
        "Open a landed cost",
        "Read one landed cost with its charges, per-line allocations and history.",
        &["landed cost", "freight", "allocation"],
        crate::VIEW,
        landed_costs::get_schema,
        &landed_costs::LANDED_COST_GET
    ),
    op!(
        landed_costs::CREATE,
        "Save a landed cost",
        "Save a draft landed cost allocating freight or handling charges onto posted receipts.",
        &["landed cost", "freight", "receiving"],
        crate::MANAGE_RECEIPTS,
        landed_costs::create_schema,
        &landed_costs::CREATE_OP
    ),
    op!(
        landed_costs::POST,
        "Post a landed cost",
        "Convert charges, allocate across received lines and publish landed-cost events.",
        &["landed cost", "freight", "receiving"],
        crate::POST_RECEIPTS,
        landed_costs::get_schema,
        &landed_costs::POST_OP
    ),
    op!(
        landed_costs::CANCEL,
        "Cancel a landed cost",
        "Cancel a draft landed cost.",
        &["landed cost", "freight", "receiving"],
        crate::MANAGE_RECEIPTS,
        landed_costs::reason_schema,
        &landed_costs::CANCEL_OP
    ),
    op!(
        landed_costs::REVERSE,
        "Reverse a landed cost",
        "Reverse a posted landed cost allocation.",
        &["landed cost", "freight", "receiving"],
        crate::POST_RECEIPTS,
        landed_costs::reason_schema,
        &landed_costs::REVERSE_OP
    ),
];

static GUIDES: &[bilibi_agent_api::Guide] = &[bilibi_agent_api::Guide {
    key: "supply_chain.receiving.writes",
    title: "Receiving writes",
    summary: "Tolerance, draft receipts, posting, cancellation and reversal share one operation each with the pages.",
    keywords: &["receiving", "receipt", "tolerance"],
    capability: crate::VIEW,
    body: "Use the supply_chain.receiving.configure and supply_chain.receiving.receipt operations for the same writes the Goods receipts pages perform. List receipts and open a receipt with the view capability. The tolerance also requires the configuration grant. The receipt list matches the page: at most 100 rows, newest number first, with an optional status of draft, posted or cancelled. Each write serves every door and records history under its own operation. It lists no step-up. Preview writes nothing. Commit rechecks the live capability and the writable company lock, then runs the same private write the page uses, including receipt history, order quantities and the goods-received facts. Every write requires the page view grant and the action grant. Save may send received_on; omit it to use UTC today, and a blank received_on is refused. Reverse sends only the reason the page sends. Quantities are decimal text. Unknown fields are refused. Post takes expected_revision from the draft detail's posting_revision. Cancel and reverse send a reason. Use supply_chain.receiving.receipt.record_opening only for goods that arrived before the company started here and that the opening balance already counts: it records and posts in one step, the order counts the goods as received, a bill can then be matched on a normal order (not on an opening order), and no stock moves. It needs the supply-chain.receiving.opening-receipts.record grant. Send a reference that names the receipt in the previous system. Sending the same reference and details again returns the first receipt with already_recorded true; the same reference with other details is refused. To correct one, reverse it and record it again under a new reference. A missing grant or a stale receipt changes nothing.",
}];

inventory::submit! {
    Contribution::new(DEFINITIONS, "supply_chain/receiving.writes", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: OPERATIONS,
        guides: GUIDES,
    })
}
