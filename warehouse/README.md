# Warehouse (`supply_chain/warehouse`)

Two-step inter-warehouse transfer orders for Supply Chain (`bilibi-supply-chain-warehouse`): create a draft order between a source and destination location, ship in one or more partial shipments into an in-transit location with per-line lot allocations, receive in one or more partial receipts against those shipped lines at the destination, and cancel unshipped drafts or close short-received orders with explicit transit variance.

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

`tenant_owner` holds all five capabilities; `RoleDefinition::staff` holds all four operational capabilities (`view`, `transfers.manage`, `transfers.ship`, `transfers.receive`), excluding `configuration.manage`.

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

In warehouse slice 1, the bridge to Factory Inventory is the published versioned `shipment_shipped`, `receipt_received`, and `order_closed` v1 event contract above. `bilibi-dom-factory` (`factory/inventory`) is unchanged in this slice; the `factory/inventory` event subscriber is a follow-up slice in `bilibi-dom-factory` that should:

1. Subscribe to `supply_chain/warehouse.shipment_shipped`, `supply_chain/warehouse.receipt_received`, and `supply_chain/warehouse.order_closed` (version `1`), handing off work to a queue worker keyed by `event.key` under a system principal granted `factory.inventory.configuration.manage`.
2. On `shipment_shipped`, resolve `item_ref` -> `commerce_inventory_items.sku`, `unit` -> `factory_inventory_units.code`, `source_location_code` / `in_transit_location_code` -> `factory_inventory_locations.code`, and `line.lot_code` -> `factory_inventory_identities.id` (when present), then post `record_transfer` from `source_location_code` to `in_transit_location_code` with `request_id = event.key`.
3. On `receipt_received`, resolve the same material, unit, locations, and lot identity, and post `record_transfer` from `in_transit_location_code` to `destination_location_code` with `request_id = event.key`.
4. On `order_closed`, when `variance_line` is non-null, clear `variance_quantity` out of `in_transit_location_code` (for that material, unit, and lot identity) via `record_consumption` or `record_correction` citing `reason`, so no stock remains stranded in transit. Land unresolvable lines in an exceptions table for retry rather than dropping them.

## Pages, menu and AI Connect

- **Menu:** `Transfer orders` (`/supply-chain/transfer-orders`) under `Supply chain`.
- **List page (`/supply-chain/transfer-orders`):** `Transfer orders` tab (status filter, search, company filter, create draft modal, default in-transit location modal) and `In transit` tab (live in-transit balances by shipment and lot).
- **Detail page (`/supply-chain/transfer-orders/{id}`):** order facts, action bar (`Edit draft`, `Ship goods`, `Receive goods`, `Cancel order`, `Close transfer`), order lines, shipments, receipts, and append-only status history.
- **Global search & records:** registers `supply_chain.warehouse.transfer_order` in `base/grid`, `base/records`, and `base/search`.
- **AI Connect (`/api/v1`, `/mcp`):** `supply_chain.warehouse.transfer_order.{list,get,create,update,cancel,ship,receive,close}`, `supply_chain.warehouse.in_transit.list`, `supply_chain.warehouse.in_transit_location.{get,configure}`, and guide `supply_chain.warehouse.writes`. Order mutations (`update`, `cancel`, `ship`, `receive`, `close`) enforce `expected_revision`.
