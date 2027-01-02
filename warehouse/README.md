# Warehouse (`supply_chain/warehouse`)

Two-step inter-warehouse transfer orders and outbound picking and packing lists for Supply Chain (`bilibi-supply-chain-warehouse`): create a draft transfer order between a source and destination location, ship in one or more partial shipments into an in-transit location with per-line lot allocations, receive in one or more partial receipts against those shipped lines at the destination, cancel unshipped drafts or close short-received orders with explicit transit variance, and fulfill confirmed sales orders through [outbound picking lists and packing lists](#outbound-picking-lists-and-packing-lists-scm-wh-2).

Warehouse is its own module rather than part of `purchasing` or `receiving`: supplier procurement and purchase-order receiving remain independent, and Factory Inventory's instant point-to-point `record_transfer` stays in place for simple staging moves.

## Facade

Resolve `Warehouse` at `supply_chain/warehouse.warehouse` (`bilibi_supply_chain_warehouse::SERVICE`). Every call takes a sealed `Scope`, proves work access through `bilibi_company::authorize_work_target` (for an explicit company ID, company list, or the order's company), and runs writes inside `MutationBoundary` under `bilibi_company::require_writable(.., true)`.

| Operations | Capability suffix under `supply-chain.warehouse` |
| --- | --- |
| `get_in_transit_location`, `list_transfer_orders`, `list_transfer_orders_in`, `get_transfer_order`, `get_transfer_order_in_tenant`, `find_transfer_order_by_number`, `list_in_transit`, `list_in_transit_in` | `view` |
| `configure_in_transit_location` | `configuration.manage` |
| `create_transfer_order`, `update_transfer_order`, `cancel_transfer_order`, `close_transfer_order` | `transfers.manage` |
| `ship_transfer_order` | `transfers.ship` |
| `receive_transfer_order` | `transfers.receive` |

`tenant_owner` holds all eight capabilities (transfer orders plus [picking and packing](#capabilities--settings)); the [Warehouse role](../purchasing/README.md#upgrade-and-assignment) holds all seven operational capabilities (`view`, `transfers.manage`, `transfers.ship`, `transfers.receive`, `picking.manage`, `picking.pick`, `packing.pack`), excluding `configuration.manage`.

## Lifecycle and lot traceability

- **In-transit location:** configured at tenant or company scope through Base Settings (`supply_chain.warehouse.in_transit_location_code`), or overridden on a draft transfer order. On the first shipment, if the order does not already specify an override, the resolved company setting is saved onto the order so all partial shipments and receipts use the same in-transit location. Shipping refuses when neither is set or when the in-transit location equals source or destination.
- **Statuses:** `draft`, `partially_shipped`, `in_transit`, `partially_received`, `received`, `closed`, `cancelled`.
- **Partial shipments:** `ship_transfer_order` creates a numbered `TransferShipment` (`shipment_number` 1, 2, … per order) with `TransferShipmentLine` rows, each naming a `transfer_order_line_id`, optional `lot_code`, and positive `quantity` (up to 4 decimal places). One order line may be split across multiple lot rows in a single shipment or across multiple shipments, up to `ordered_quantity`.
- **Partial receipts:** `receive_transfer_order` creates a numbered `TransferReceipt` (`receipt_number` 1, 2, … per order) whose lines reference open `shipment_line_id` allocations, preserving the exact lot code and remaining in-transit quantity (`shipped_quantity - received_quantity - transit_variance_quantity`). When every ordered unit is shipped and received, the order transitions to `received`.
- **Cancel vs close:** `cancel_transfer_order` (with a required reason) is allowed only while `draft` (nothing shipped). `close_transfer_order` (with a required reason) closes any open shipped order (`partially_shipped`, `in_transit`, `partially_received`), posts every unreceived in-transit balance on shipment and order lines into `transit_variance_quantity`, and enforces at commit via PostgreSQL constraint trigger that zero stock remains in transit.

## Durable event contract, version 1

All three events record atomically in the write's `MutationTransaction`, ordered per tenant and publisher under subject `transfer_order:<transfer_order_id>`. Multi-line shipments, receipts, and closures emit one event per line in line order with 1-based `part_index` and `part_count`.

| Name | Subject | Key | Meaning |
| --- | --- | --- | --- |
| `supply_chain/warehouse.shipment_shipped` | `transfer_order:<id>` | `shipment:<shipment_id>:line:<line_number>` | One shipment line left `source_location_code` into `in_transit_location_code`. |
| `supply_chain/warehouse.receipt_received` | `transfer_order:<id>` | `receipt:<receipt_id>:line:<line_number>` | One receipt line arrived at `destination_location_code` from `in_transit_location_code`. |
| `supply_chain/warehouse.order_closed` | `transfer_order:<id>` | `close:<transfer_order_id>:part:<part_index>` | The transfer order closed; `variance_line` carries any unreceived in-transit balance to clear out of `in_transit_location_code` (`null` when zero remained in transit). |

- **`shipment_shipped` v1 payload:** `company_id`, `transfer_order_id`, `transfer_number`, `shipment_id`, `shipment_number`, `shipped_on`, `shipped_at` (UTC ISO-8601), `source_location_code`, `in_transit_location_code`, `destination_location_code`, `carrier_reference`, `notes`, `part_index`, `part_count`, `line` (`id`, `line_number`, `transfer_order_line_id`, `order_line_number`, `item_ref`, `description`, `unit`, `lot_code`, `quantity`).
- **`receipt_received` v1 payload:** `company_id`, `transfer_order_id`, `transfer_number`, `receipt_id`, `receipt_number`, `received_on`, `received_at` (UTC ISO-8601), `source_location_code`, `in_transit_location_code`, `destination_location_code`, `notes`, `part_index`, `part_count`, `line` (`id`, `line_number`, `transfer_order_line_id`, `order_line_number`, `shipment_id`, `shipment_number`, `shipment_line_id`, `item_ref`, `description`, `unit`, `lot_code`, `quantity`).
- **`order_closed` v1 payload:** `company_id`, `transfer_order_id`, `transfer_number`, `closed_at` (UTC ISO-8601), `reason`, `source_location_code`, `in_transit_location_code`, `destination_location_code`, `part_index`, `part_count`, `variance_line` (`null` or `{ shipment_id, shipment_number, shipment_line_id, transfer_order_line_id, order_line_number, item_ref, description, unit, lot_code, variance_quantity }`).

## Factory inventory integration notes

The bridge to Factory Inventory is the published versioned `shipment_shipped`, `receipt_received`, and `order_closed` v1 event contract above. `bilibi-dom-factory` (`factory/inventory`) subscribes as `factory/inventory.warehouse_transfers` and enqueues `factory/inventory/warehouse-transfer` as the `factory-inventory` principal:

1. It subscribes to `supply_chain/warehouse.shipment_shipped`, `supply_chain/warehouse.receipt_received`, and `supply_chain/warehouse.order_closed` (version `1`), handing off work to a queue worker keyed by `event.key` under a system principal granted `factory.inventory.configuration.manage`.
2. On `shipment_shipped`, it resolves `item_ref` -> `commerce_inventory_items.sku`, `unit` -> `factory_inventory_units.code`, `source_location_code` / `in_transit_location_code` -> `factory_inventory_locations.code`, and `line.lot_code` -> `factory_inventory_identities.id` (when present), then posts `record_transfer` from `source_location_code` to `in_transit_location_code` with `request_id = event.key`.
3. On `receipt_received`, it resolves the same material, unit, locations, and lot identity, and posts `record_transfer` from `in_transit_location_code` to `destination_location_code` with `request_id = event.key`.
4. On `order_closed`, when `variance_line` is non-null, it clears `variance_quantity` out of `in_transit_location_code` (for that material, unit, and lot identity) via `record_consumption` or `record_correction` citing `reason`, so no stock remains stranded in transit. It lands unresolvable lines in an exceptions table for retry rather than dropping them.

## Pages, menu and AI Connect

- **Menu:** `Transfer orders` (`/supply-chain/transfer-orders`) under `Supply chain` → `Warehouse`.
- **List page (`/supply-chain/transfer-orders`):** `Transfer orders` tab (status filter, search, company filter, create draft modal, default in-transit location modal) and `In transit` tab (live in-transit balances by shipment and lot).
- **Detail page (`/supply-chain/transfer-orders/{id}`):** order facts, action bar (`Edit draft`, `Ship goods`, `Receive goods`, `Cancel order`, `Close transfer`), order lines, shipments, receipts, and append-only status history.
- **Global search & records:** registers `supply_chain.warehouse.transfer_order` in `base/grid`, `base/records`, and `base/search`.
- **AI Connect (`/api/v1`, `/mcp`):** `supply_chain.warehouse.transfer_order.{list,get,create,update,cancel,ship,receive,close}`, `supply_chain.warehouse.in_transit.list`, `supply_chain.warehouse.in_transit_location.{get,configure}`, and guide `supply_chain.warehouse.writes`. Order mutations (`update`, `cancel`, `ship`, `receive`, `close`) enforce `expected_revision`.

## Outbound picking lists and packing lists (SCM-WH-2)

Outbound picking lists (`PKL-<n>`) and packing lists (`PKG-<n>`) fulfill confirmed sales orders from a warehouse location with bin-ordered pick sequences, lot allocations, partial/short picks, multi-package packing lists with weights and dimensions, PDF printing, and a durable v1 completion event.

### Capabilities & settings

| Operations | Capability suffix under `supply-chain.warehouse` |
| --- | --- |
| `get_default_picking_location`, `list_confirmed_sales_orders`, `list_confirmed_sales_orders_in`, `list_picking_lists`, `list_picking_lists_in`, `get_picking_list`, `get_picking_list_in_tenant`, `list_packing_lists`, `list_packing_lists_in`, `get_packing_list`, `get_packing_list_in_tenant` | `view` |
| `configure_default_picking_location` | `configuration.manage` |
| `create_picking_list`, `update_picking_list`, `cancel_picking_list`, `create_packing_list`, `update_packing_list`, `cancel_packing_list` | `picking.manage` |
| `confirm_pick` | `picking.pick` |
| `complete_packing_list` | `packing.pack` |

- **Default picking location:** configured at tenant or company scope through Base Settings (`supply_chain.warehouse.default_picking_location_code`).

### Commerce sales order intake (`supply_chain/warehouse.sales_orders`)

Warehouse subscribes to `commerce/sales.order_confirmed` (v1 and v2) and `commerce/sales.order_status_changed` (v1 and v2) without naming Commerce crates or reading Commerce tables. Incoming confirmed sales orders and their lines are staged idempotently by `event_id` and `event_key` in `supply_chain_warehouse_sales_orders` and `supply_chain_warehouse_sales_order_lines`. Staff and agents can create picking lists directly from open order lines (either on the `Confirmed sales orders` tab of `/supply-chain/picking-lists` or by passing `sales_order_id` with empty `lines` to `supply_chain.warehouse.picking_list.create`), or enter manual picking lists when Commerce is unmounted.

When Commerce is mounted, install the version that provides `commerce/sales.shipped_lines` before upgrading Warehouse. The read uses existing deliveries, including those shipped before the upgrade. No data import or new grants are needed. A failed shipment check stops the operation.

The queue counts open lines and shows quantities by unit. A delivery draft does not reduce the pick balance. Once shipped or delivered, its quantity reduces that order line. Only the portion already reserved by the same completed packing list counts against both records once. A cancelled shipment releases its share. The agent read reports active reservations in `allocated_quantity` and additional dispatches in `shipped_elsewhere`.

Saving and confirming check these quantities again under the company lock. The pick sheet keeps the original request and shows how much can still be picked. When shipments or a cancelled or unconfirmed sales order reduce what can be picked, **Confirm pick** stays available for any remaining requested quantity so staff can close the unpickable part as short while picking more than the pickable balance stays refused; the dialog states the reason it cannot be picked. On a phone the unit appears beside each quantity and the bin appears below the item when set.

With both domains mounted, run `BILIBI_ENV=development cargo run -p bilibi-supply-chain-walkthrough --bin shipped-lines` against a fresh disposable `DATABASE_URL` to check the dispatch, packing and access rules.

### Picking, shared lot allocation & short picks

- **Sales order quantities:** Every line on a linked pick reserves the matching order line. An added row can split a quantity across bins. If the item and unit match more than one order line, use the original row or supply `source_order_line_number`. All splits together must fit the open quantity. A short pick releases its share.
- **Pick sequence:** each line carries an optional `bin_code` and a 1-based `pick_sequence`. When `pick_sequence` is omitted, lines are sequenced automatically by `bin_code NULLS LAST, line_number`.
- **Shared lot allocation:** `confirm_pick` reuses `validate::validate_lot_allocations` (the same validator used by transfer-order shipping) so lot code rules, decimal precision (up to 4 places), and remaining-quantity caps stay identical across transfers and outbound picks.
- **Partial & short picks:** pickers can confirm partial quantities across multiple pick waves (`draft` → `in_progress` → `picked` → `packed`, or `cancelled`), or close a shortage on any line by recording `short_quantity` with a required `reason`. Once every line satisfies `picked_quantity + short_quantity = requested_quantity`, the picking list moves to `picked` (or directly to `packed` if all picked allocations are already packed and no draft packing lists remain). Status history records the picked and short quantities alongside the short reason and actor. On the picking list page (desktop and phone), any shortage displays a top summary with picked and short counts, reason, actor and follow-up actions for the open balance, and on a phone, the pick lines view keeps requested, picked, short, remaining and the short reason visible.
- **Stale pick refusal and reviewed reset:** when another shipment or update reduces the pickable balance while the **Confirm pick** dialog is open, saving still refuses over-picking, explains the changed balance (and shows delivery provenance when `commerce/sales.shipped_lines` supplies optional `delivery_id`, `delivery_number` and `shipped_at` fields), and offers a reviewed reset button that clears stale pick entries while keeping any entered shortage and reason for review before confirming.

### Packing lists, PDF printing & `packing_completed` v1 event

- **Packages:** a packing list (`draft` → `packed` | `cancelled`) groups unpacked `PickingAllocation` quantities from an `in_progress` or `picked` picking list into numbered packages (`package_number`, `package_type`, optional `gross_weight`, `net_weight`, `weight_unit`, `length`, `width`, `height`, `dimension_unit`, `notes`), refusing `net_weight > gross_weight` or packing beyond unpacked lot quantities. Completing a packing list transitions a `picked` picking list to `packed` once all allocations are packed and no other draft packing lists remain.
- **Explicit delivery draft matching:** when Commerce provides the optional `commerce/sales.delivery_drafts` read port, **Create packing list** and **Edit shipping details** offer unclaimed draft deliveries for the same sales order so warehouse staff can explicitly select one to prefill `ship_to` and `reference` and record `matched_delivery_id` / `matched_delivery_number`. A partial unique index and write-lock recheck prevent two active packing lists from claiming the same delivery draft and refuse completing a packing list if the matched draft is no longer open.
- **PDF printing:** `GET /supply-chain/packing-lists/{id}/pdf` renders an A4 PDF via Base Templates (`supply_chain.warehouse.packing_list`, English & Bahasa Melayu defaults) and Base Artifacts (`PackingPrint`), matching Commerce's delivery-order print path. When the server's PDF engine (Chromium) is missing or times out, this and the picking list PDF answer with the Platform's refusal sentence (`bilibi_artifacts::Error::into_print_error`) and a link back to the list, not an internal error.
- **Durable event (`supply_chain/warehouse.packing_completed`, v1):** completing a packing list emits one event per packed line atomically in the write's `MutationTransaction`, ordered under subject `packing_list:<packing_list_id>` with idempotency key `packing_list:<packing_list_id>:line:<part_index>`. Payload includes `company_id`, `packing_list_id`, `packing_number`, `picking_list_id`, `picking_number`, `warehouse_location_code`, `sales_order_id`, `sales_order_number`, `customer_kind`, `customer_id`, `customer_code`, `ship_to`, `reference`, `notes`, `matched_delivery_id`, `matched_delivery_number`, `packed_at` (UTC ISO-8601), `package_count`, `part_index`, `part_count`, `package` (`id`, `package_number`, `package_type`, `gross_weight`, `net_weight`, `weight_unit`, `length`, `width`, `height`, `dimension_unit`, `notes`), and `line` (`id`, `line_number`, `picking_list_line_id`, `picking_allocation_id`, `source_order_line_number`, `product_id`, `item_ref`, `description`, `unit`, `lot_code`, `quantity`).
- **Delivery orders.** Commerce collects the parts by packing list and uses the source order line and lot quantities to draft delivery orders for linked sales. A manual pick without a sales order has no linked delivery. Completing a packing list does not deduct stock.

### Picking & packing pages, menu and AI Connect

New and edit picking list forms show each line as a card instead of a wide table so inputs stay readable on a phone. Code fields use searchable pickers built from the company's saved Warehouse codes—plus Factory Inventory and Core Product catalogs when mounted and permitted—and still accept custom or scanned entries where allowed:

- **Locations** (drafts, default picking location and sales-order location modal): Factory Inventory locations and previously used Warehouse locations.
- **Items, units and bins** (picking drafts): for manual drafts, Factory Inventory materials and units, Core products and previously used Warehouse codes (listing bins at the selected warehouse location first); picking a known item fills its description and unit, and switching items clears stale auto-filled values. For sales-order-linked draft edits, item and unit choices come from the sales order's lines without custom entry.
- **Lot codes** (**Confirm pick**): available Factory Inventory lots matching the line's SKU (listing lots at the picking location first) plus the company's saved lot codes for the list's items; custom scanned codes keep their exact case.
- **Package types and units** (packing drafts): previously used company values and Factory Inventory units.

Enter a quantity for each lot on its pick line; picked and short quantity fields show the line's unit, and multiple splits on a line appear as separate cards. Leave a line blank to pick later. Enter after a lot code advances to quantity, then Enter adds a split on that line. A short quantity and reason close only that shortage.

The packing draft starts with a package per unpacked lot. Move a lot to another package to pack them together. To split a lot across packages, reduce its quantity and use **Add picked lot** in the other package. **Edit shipping details** changes only the destination, reference, matched delivery draft and notes. **Edit packages** replaces the draft packages. Review every lot and quantity before completing. The PDF shows weight and dimensions once per package. On phones, each packing list card displays the packing number, status, permitted customer, sales order and reference, destination, and quantity by unit with package count; tapping the card opens the packing list and any picking list link stays a separate related-record pill.

- **Menu:** `Picking lists` (`/supply-chain/picking-lists`) and `Packing lists` (`/supply-chain/packing-lists`) under `Supply chain` → `Warehouse`.
- **Detail pages:** `/supply-chain/picking-lists/{id}` (sequenced pick lines, lot allocations, packing list creation, draft edit, cancel, history) and `/supply-chain/packing-lists/{id}` (packages, packed lot items, edit shipping details, edit packages, complete packing, cancel, history, and PDF print link).
- **Global search & records:** registers `supply_chain.warehouse.picking_list` and `supply_chain.warehouse.packing_list` in `base/grid`, `base/records`, and `base/search`.
- **AI Connect (`/api/v1`, `/mcp`):** `supply_chain.warehouse.picking_location.{get,configure}`, `supply_chain.warehouse.sales_order.list`, `supply_chain.warehouse.picking_list.{list,get,create,update,pick,cancel}`, and `supply_chain.warehouse.packing_list.{list,get,create,update,complete,cancel}`. `picking_list.{update,pick,cancel}` and `packing_list.{update,complete,cancel}` enforce `expected_revision`.

## Upgrade notes for agents

Confirmed sales orders searches the full set of open orders by number, customer
code and customer name. Existing installations need no schema, permissions or
configuration changes. Without a reader the page shows only Warehouse orders.

To add read-only shipment comparisons from an Extension:

1. Mount this revision and depend on the mounted
   `bilibi-supply-chain-warehouse` crate from the Extension adapter. Use its
   exported types in [external_shipments.rs](src/external_shipments.rs).
2. Implement `ExternalShipmentProvider::read`. Return an `ExternalShipmentFuture`
   using the borrowed PostgreSQL client and sealed scope. Recheck
   `bilibi_company::authorize_work_target(client, scope, query.company_id, VIEW)`
   and any source permissions. Read only the caller's tenant and that company.
   Return `Ok(None)` for a hidden source, including when the reader lacks access.
3. Filter by the trimmed search text, including the external order number and
   customer PO. With no search, list all visible shipments. Count matches before
   paging and sort deterministically. Return `Ok(Some(ExternalShipmentPage { total,
   warning, orders }))` for the requested one-based page and page size. Keep the
   total even for an empty page. Warehouse combines companies in name order and
   pages shipments independently of the open orders.
4. Fill each `ExternalShipment` with reader-safe text, read and comparison times,
   and `ExternalShipmentLine` quantities in the line's unit. Include each
   `PostedSlip` number and quantity. The optional linked order key is display
   text only. Signal an unavailable, stale or incomplete comparison with
   `ShipmentWarning` so the page can distinguish a warning from a true miss.
5. Register one contribution in the Extension module using its own provenance.
   The [fixture adapter](../fixtures/walkthrough/src/shipment_provider.rs)
   illustrates the contract.

```rust
inventory::submit! {
    Contribution::new(
        EXTERNAL_SHIPMENTS, "example/reader.shipments", provenance!(),
        &ExternalShipments { provider: &Reader },
    )
}
```

Only a displayed open Warehouse order can start a pick. The comparison never
supplies a draft or changes submission checks, allocations or events.

Run `cargo run -p bilibi-supply-chain-walkthrough --bin shipment-lookup` with
`BILIBI_ENV=development` and `DATABASE_URL` pointing at a fresh disposable
database. Run the `warehouse` binary on another fresh database for picking
without a provider.

### Delivery draft matching and shipment provenance (Commerce follow-up)

Migration `supply-chain-warehouse-004-packing-delivery-match` adds nullable
`matched_delivery_id` and `matched_delivery_number` columns and a partial unique
index to `supply_chain_warehouse_packing_lists`. Existing rows require no
backfill, and Warehouse works without Commerce changes.

To enable explicit delivery draft matching and stale-pick shipment provenance in
Commerce (`commerce/sales`):

1. Contribute read-only port `commerce/sales.delivery_drafts` to
   `bilibi_ports::PORTS`. Accept `{"company_id": <i64>, "order_id": <i64>}`,
   recheck Warehouse work access (`supply-chain.warehouse.view`,
   `supply-chain.warehouse.picking.manage`, or
   `supply-chain.warehouse.packing.pack`) on `company_id`, and return a JSON
   array of open `draft` deliveries for that order:
   `{"id", "number", "ship_to", "reference", "packing_list_id", "lines": [{"order_line_number", "quantity"}]}`.
2. Update the `commerce/sales` `packing_completed` subscriber to honour the
   optional `matched_delivery_id` field on `supply_chain/warehouse.packing_completed`
   v1 events so completing a matched packing list links or reconciles that draft
   instead of creating a duplicate delivery order.
3. Optionally include `delivery_id`, `delivery_number` and `shipped_at` (UTC
   ISO-8601) on `commerce/sales.shipped_lines` entries when permitted for the
   caller so stale-pick refusals name the shipment and time.

Run `BILIBI_ENV=development cargo run -p bilibi-supply-chain-walkthrough --bin bay-followups`
against a fresh disposable `DATABASE_URL` with Commerce mounted to verify short
pick visibility, explicit delivery draft matching, duplicate-match refusal,
two-session stale pick reset and packing list phone cards.
