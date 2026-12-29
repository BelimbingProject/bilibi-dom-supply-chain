//! The Purchasing writes other than amendment. Amendment stays
//! `supply_chain.purchasing.order.amend`.
use super::{orders, reads, refresh_suppliers, requests, suppliers, support};
use crate::MODULE;
use bilibi_agent_api::{Channels, Definitions, Handler, Operation, DEFINITIONS};
use bilibi_module_registry::{Contribution, Provenance};

macro_rules! read_op {
    ($key:expr, $title:literal, $summary:literal, $words:expr, $input:expr, $handler:expr) => {
        Operation {
            key: $key,
            title: $title,
            summary: $summary,
            keywords: $words,
            capability: crate::VIEW,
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
        reads::SUPPLIERS,
        "List suppliers",
        "List this company's suppliers, as the Suppliers page does.",
        &["supplier", "purchasing"],
        reads::company_schema,
        &reads::SUPPLIER_LIST
    ),
    read_op!(
        reads::TAX_CODES,
        "List tax codes",
        "List this company's tax codes, as the Suppliers page does.",
        &["tax", "purchasing"],
        reads::company_schema,
        &reads::TAX_LIST
    ),
    Operation {
        capability: crate::VIEW_REQUESTS,
        output: || serde_json::json!({"type":"object","properties":{
            "records":{"type":"array","items":{"type":"object"},"description":"Request summaries. Use id as request_id in request.get."},
            "total":{"type":"integer","description":"Visible matches before paging."}
        }}),
        ..read_op!(
            reads::REQUESTS,
            "List purchase requests",
            "Search purchase requests. Returns a page of summaries and the total number of matches.",
            &["request", "purchasing"],
            reads::request_schema,
            &reads::REQUEST_LIST
        )
    },
    Operation {
        capability: crate::VIEW_REQUESTS,
        output: || serde_json::json!({"type":"object","properties":{
            "record":{"type":"object","description":"Purchase request with lines, files and revision."}
        }}),
        ..read_op!(
            reads::REQUEST,
            "Read a purchase request",
            "Read a purchase request with its justification, items, quantities and estimated prices.",
            &["request", "purchasing", "lines"],
            reads::request_get_schema,
            &reads::REQUEST_GET
        )
    },
    read_op!(
        reads::ORDERS,
        "List purchase orders",
        "List orders and current lines. Sort by next_due or filter overdue before paging.",
        &[
            "order",
            "purchasing",
            "what have we ordered",
            "late deliveries from suppliers"
        ],
        reads::order_schema,
        &reads::ORDER_LIST
    ),
    read_op!(
        reads::ORDER,
        "Read a purchase order",
        "Read one purchase order, its current lines, status history and amendments.",
        &["order", "purchasing"],
        reads::order_get_schema,
        &reads::ORDER_GET
    ),
    read_op!(
        reads::PRICE_AGREEMENTS,
        "List price agreements",
        "List this company's supplier price agreements.",
        &["price", "agreement", "purchasing"],
        reads::price_list_schema,
        &reads::PRICE_LIST
    ),
    read_op!(
        reads::PRICE_AGREEMENT,
        "Read a price agreement",
        "Read one supplier price agreement.",
        &["price", "agreement", "purchasing"],
        reads::price_get_schema,
        &reads::PRICE_GET
    ),
    read_op!(
        reads::RETURNS,
        "List purchase returns",
        "List this company's purchase returns and their lines.",
        &["return", "purchasing"],
        reads::return_list_schema,
        &reads::RETURN_LIST
    ),
    read_op!(
        reads::RETURN,
        "Read a purchase return",
        "Read one purchase return and its lines.",
        &["return", "purchasing"],
        reads::return_get_schema,
        &reads::RETURN_GET
    ),
    op!(
        "supply_chain.purchasing.order.refresh_suppliers",
        "Refresh order suppliers",
        "Send the supplier links for up to 100 existing purchase orders after an upgrade.",
        &["supplier", "purchase order", "matching"],
        crate::CONFIGURE,
        refresh_suppliers::schema,
        &refresh_suppliers::Refresh
    ),
    op!(
        suppliers::CREATE,
        "Add a supplier",
        "Add a supplier for this company.",
        &["supplier", "purchasing"],
        crate::MANAGE_SUPPLIERS,
        suppliers::supplier_create_schema,
        &suppliers::SUPPLIER_CREATE
    ),
    op!(
        suppliers::UPDATE,
        "Change a supplier",
        "Activate or deactivate a supplier, or link an unlinked supplier to its Core vendor.",
        &["supplier", "purchasing", "link vendor"],
        crate::MANAGE_SUPPLIERS,
        suppliers::supplier_update_schema,
        &suppliers::SUPPLIER_UPDATE
    ),
    op!(
        suppliers::TAX_CREATE,
        "Add a tax code",
        "Add a tax code and its rate for this company.",
        &["tax", "purchasing"],
        crate::CONFIGURE,
        suppliers::tax_create_schema,
        &suppliers::TAX_CREATE_OP
    ),
    op!(
        suppliers::TAX_UPDATE,
        "Activate or deactivate a tax code",
        "Set whether a tax code is active.",
        &["tax", "purchasing"],
        crate::CONFIGURE,
        suppliers::tax_update_schema,
        &suppliers::TAX_UPDATE_OP
    ),
    op!(
        requests::CREATE,
        "Save a purchase request",
        "Save a draft purchase request, with optional photos or files.",
        &[
            "request",
            "purchasing",
            "ask to buy something",
            "running low on stock",
            "photo",
            "file",
            "attachment"
        ],
        crate::MANAGE_REQUESTS,
        requests::create_schema,
        &requests::REQUEST_CREATE
    ),
    op!(
        requests::UPDATE,
        "Edit a draft purchase request",
        "Correct a draft purchase request and its lines.",
        &["request", "edit", "draft", "correct"],
        crate::MANAGE_REQUESTS,
        requests::update_schema,
        &requests::REQUEST_UPDATE
    ),
    op!(
        requests::ATTACH_FILES,
        "Attach files to a purchase request",
        "Attach photos or files to a draft purchase request.",
        &["request", "purchasing", "photo", "file", "attachment"],
        crate::MANAGE_REQUESTS,
        requests::attach_files_schema,
        &requests::REQUEST_ATTACH_FILES
    ),
    op!(
        requests::SUBMIT,
        "Confirm a purchase request or send it for approval",
        "Confirm a draft, or a submitted request not yet in Workflow, directly, or submit it to Workflow when a rule is published.",
        &["request", "purchasing", "confirm", "approve"],
        crate::MANAGE_REQUESTS,
        requests::submit_schema,
        &requests::REQUEST_SUBMIT
    ),
    op!(
        requests::CANCEL,
        "Cancel a purchase request",
        "Cancel a draft, submitted or approved purchase request.",
        &["request", "purchasing"],
        crate::MANAGE_REQUESTS,
        requests::reason_schema,
        &requests::REQUEST_CANCEL
    ),
    op!(
        orders::CREATE,
        "Save a purchase order",
        "Save a draft purchase order.",
        &[
            "order",
            "purchasing",
            "buy materials from a supplier",
            "order more stock",
            "reorder goods"
        ],
        crate::MANAGE_ORDERS,
        orders::create_schema,
        &orders::ORDER_CREATE
    ),
    op!(
        orders::UPDATE,
        "Edit a draft purchase order",
        "Correct a draft purchase order before sending it for approval.",
        &["order", "purchasing", "edit", "draft", "correct"],
        crate::MANAGE_ORDERS,
        orders::update_schema,
        &orders::ORDER_UPDATE
    ),
    op!(
        orders::CREATE_FROM_REQUEST,
        "Order an approved request",
        "Draft a purchase order from an approved request.",
        &["order", "request", "purchasing"],
        crate::MANAGE_ORDERS,
        orders::from_request_schema,
        &orders::ORDER_FROM_REQUEST
    ),
    op!(
        orders::SUBMIT,
        "Confirm a purchase order or send it for approval",
        "Confirm an order, submit it to Workflow or notify people who can confirm it.",
        &["order", "purchasing", "confirm", "approve"],
        crate::MANAGE_ORDERS,
        orders::submit_schema,
        &orders::ORDER_SUBMIT
    ),
    op!(
        super::email::KEY,
        "Email a purchase order",
        "Email the approved order to the supplier’s saved address. Review the recipient and message before sending.",
        &["order", "purchasing", "send", "supplier", "email"],
        crate::MANAGE_ORDERS,
        super::email::schema,
        &super::email::EMAIL
    ),
    op!(
        orders::SEND,
        "Mark a purchase order as sent",
        "Record an order already sent outside Bilibi. This does not send email.",
        &["order", "purchasing"],
        crate::MANAGE_ORDERS,
        orders::send_schema,
        &orders::ORDER_SEND
    ),
    op!(
        orders::CLOSE,
        "Close a purchase order",
        "Close a sent or partly received purchase order.",
        &["order", "purchasing"],
        crate::MANAGE_ORDERS,
        orders::decision_schema,
        &orders::ORDER_CLOSE
    ),
    op!(
        orders::CANCEL,
        "Cancel a purchase order",
        "Cancel an open purchase order.",
        &["order", "purchasing"],
        crate::CANCEL_ORDERS,
        orders::decision_schema,
        &orders::ORDER_CANCEL
    ),
];

static GUIDES: &[bilibi_agent_api::Guide] = &[bilibi_agent_api::Guide {
    key: "supply_chain.purchasing.writes",
    title: "Purchasing writes",
    summary: "Suppliers, tax codes, purchase requests and purchase orders share one operation each with the pages.",
    keywords: &["purchasing", "supplier", "request", "order"],
    capability: crate::VIEW,
    body: "Use the supply_chain.purchasing.supplier, tax_code, request and order operations for the same writes the Supply chain pages perform. Use requests.view for purchase requests and purchasing view for suppliers, tax codes, orders, price agreements and returns. Direct confirmation without a Workflow rule requires direct.approve. Read one order, including its history and amendments, with supply_chain.purchasing.order.get; read one price agreement with supply_chain.purchasing.price_agreement.get and one return, including its lines, with supply_chain.purchasing.return.get. Supplier and tax-code lists return every row by default. Request and order lists default to 100 rows, newest number first. Page through request.list with limit and offset until you reach total. Use the row id as request_id in supply_chain.purchasing.request.get to see the lines. For late deliveries use order.list with overdue true and sort next_due. Each outstanding line uses confirmed_on, then requested_on, then expected_on. Use supply_chain.purchasing.order.update to correct a draft purchase order (with expected_revision from order.list or order.get; omit fields, lines or charges to keep them, send blank reference, notes or expected_on to clear them, and pass pricing_revision from preview as expected_pricing when replacing lines). Amendment of an approved, sent or returned amended order stays supply_chain.purchasing.order.amend. Each write serves every door and records history under its own operation. It lists no step-up. Preview writes nothing. Commit rechecks the live capability and the writable company lock, then runs the same private write the page uses, including request history and order facts. Every write requires the page view grant and the action grant. Create from request copies the approved request lines and starts the order with an empty custom_fields object. An opening order finished in a previous system before the company started here. No operation records one. It publishes no order facts, so a bill cannot match it, and it takes no amendment, no normal goods receipt and no purchase return. Preview supply_chain.purchasing.request.submit or supply_chain.purchasing.order.submit and commit the unchanged operation after approval. When notify_confirmers is true, the order goes to staff for confirmation. Otherwise the record goes to Workflow if requires_approval is true, or is confirmed directly if false. Use supply_chain.purchasing.request.approval.* and supply_chain.purchasing.order.approval.* (.decide, .recall and .rules) for review and company rules. To email an approved order, use supply_chain.purchasing.order.email with expected_revision, review to, reply_to, reply_to_name, subject and body, then commit the unchanged operation after approval. Check order.get for the result. Use order.send only for orders already sent outside Bilibi. For order update, send, close or cancel, take expected_revision from the current list row or order detail. For order create, update and amend, pass pricing_revision from preview as expected_pricing to fence tax rates, agreement prices and the approval rule. Quantities, rates and prices are decimal strings. Unknown fields are refused. Do not invent suppliers, tax codes, currencies or units. A missing grant or a stale transition changes nothing.",
}];

inventory::submit! {
    Contribution::new(DEFINITIONS, "supply_chain/purchasing.writes", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: OPERATIONS,
        guides: GUIDES,
    })
}
