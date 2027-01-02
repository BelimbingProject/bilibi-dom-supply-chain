# Receiving (`supply_chain/receiving`)

A company's goods receipts against purchase orders, ported from Bilimbi `Bilimbi.SupplyChain.Receiving` at `4b4f95c8effbd719077b35b9f792f3de413d8dba`. S5 owns the schema and facade; S6 adds the three pages and their menu item. See [Pages and menu](#pages-and-menu) for browser and AI Connect usage.

## Record links

Goods receipts and reversals use the Base Records kind `supply_chain.receiving.receipt`. The picker shows the receipt number. Links, notes and documents use the same company and viewing permission as the receipt page. The receipt’s own posting attachments stay with the receipt.

## Facade

Resolve `Receiving` at `supply_chain/receiving.receiving`. Every call takes a sealed `Scope` and explicit company ID. Receipt reads require `supply-chain.receiving.view`. Writes return `Outcome::Saved`, `Outcome::Refused` (with Bilimbi's sentence in `Refusal::text()`) or `Outcome::CompanyArchived`; missing capability/company remains `Error::Forbidden`/`NotFound`, as in Purchasing. Schema, SQL, validation and lifecycle helpers are private.

| Operations | Capability suffix under `supply-chain.receiving` |
| --- | --- |
| `get_settings`, `list_receipts`, `browse_receipts`, `get_receipt`, `find_receipt_by_number`, `order_receipts`, `order_line_receipts`, `list_postings` | `view` |
| `configure` | `configuration.manage` |
| `create_receipt`, `update_receipt`, `cancel_receipt` | `receipts.manage` |
| `post_receipt`, `reverse_receipt` | `receipts.post-receipt` |
| `record_opening_receipt` | `opening-receipts.record` |

Tenant Owner holds all five receipt capabilities and the three
[landed cost](#landed-costs) capabilities. Staff receives none. Assign [Warehouse](../purchasing/README.md#upgrade-and-assignment)
for receipt viewing, drafting, posting and reversal. It includes Purchasing
`orders.receive` to look up sent and partially received orders. Creation, line
replacement and posting use that lookup or purchasing `view`. Accepted quantities
require `supply-chain.purchasing.orders.receive`. Reversal requires Purchasing `receive` only when accepted quantities are nonzero. Header-only updates, cancellation and rejected-only reversals do not read Purchasing. Actor and impersonator come from the scope, never input.

`NewReceipt` takes order ID, optional `delivery_notice_id` (see [Receiving against a delivery notice](#receiving-against-a-delivery-notice)), optional ISO `received_on` (omitted = today where the company is), supplier reference, notes and at least one `NewReceiptLine`. Each line names one current order line, once, and carries accepted (`received_quantity`) and rejected quantities as decimal text. Quantities default to zero, are nonnegative, below 10^16 and have at most four decimal places; their sum is positive. Rejected quantities require a rejection reason and do not consume the order's remaining quantity. Header/line texts are trimmed, blanks become absent, and codepoint limits match Bilimbi. `ReceiptChanges` changes only supplied header fields and optionally replaces all lines. `Reversal` takes a required reason, optional date and notes, but no supplier reference override.

Statuses are `draft`, `posted`, `cancelled`; kinds are `receipt`, `reversal`. A draft posts or cancels. Posting refreshes snapshots against the current order and requires `sent`/`partially_received`. A reversal is a separate numbered posted receipt with positive-direction quantities copied from the original, not a negative edit; the original stays posted. An original is reversed once; a reversal cannot be reversed. Correct it with a new receipt. Cancelling and reversing require a reason of at most 500 codepoints.

`configure` appends a tolerance version (0–100 percent, four places); unset means zero with absent setter/time. Draft accepted quantities plus quantities already received must fit ordered quantity × (100 + tolerance) / 100. Posting rechecks the current tolerance through Purchasing. Rejected-only postings leave the order unchanged. Purchasing closes an order received in full and reopens a closed order to `partially_received` only if a reversal leaves a current line below its ordered quantity.

## Receiving against a delivery notice

A receipt may name one delivery notice of its order: `NewReceipt::delivery_notice_id`,
or `delivery_notice_id` on `supply_chain.receiving.receipt.create`. Purchasing
owns the notice. Receiving asks its facade (`notice_for_receipt_on`) when the
draft is saved, and refuses a notice that is not this order's or no longer
awaits goods (Purchasing's sentence, `Refusal::Purchasing`). The receipt keeps
the notice's id (`Receipt::delivery_notice_id`) for good, and a reversal
carries that of the receipt it reverses. An opening receipt names no notice.

Posting a receipt with accepted quantity calls Purchasing's
`record_notice_receipt_in` after `record_receipt_in`, and reversing calls
`reverse_notice_receipt_in`, both on Receiving's own mutation transaction: the
notice shows what has arrived. Every posting and reversal, with or without a
notice, also lets Purchasing [settle the order's
notices](../purchasing/README.md#goods-received-against-a-notice). A refusal
rolls the whole posting back. Reversing is never refused because the notice was
rejected. If the notice was rejected after the draft was saved, posting is
refused: cancel the draft and receive against the order without the notice.

**Receive** on a notice's page opens `/supply-chain/receive?order=<id>&notice=<id>`.
The form then names the notice, starts **Accepted** with what the notice still
has to come on each line (not the order's whole outstanding quantity, and never
more than the order line can still take) and
**Delivery order number** with the notice's own. A notice in the
address that is not this order's, or no longer awaits goods, is left out and
the form says so.

Migration `supply-chain-receiving-005-receipt-delivery-notice` adds the
nullable column; existing receipts name no notice.

## Opening receipts

A company that moves from another system may have goods receipts that already happened, against orders it still needs or against [opening orders](../purchasing/README.md#opening-orders). Their stock is already in the opening balance. Record each one with `record_opening_receipt`. A normal receipt would add the stock a second time.

- **One step.** The call records and posts the receipt. There is no opening draft.
- **For loaders in code.** No page and no AI operation records an opening receipt, because an AI connection does only what a person can do on screen. A loader calls `record_opening_receipt`, or `record_opening_receipt_in` to save its own record in the same transaction. Let people start the loader from a page under the same permission.
- **On the order.** The accepted quantities count as received, under the same order status and line rules as a normal receipt. A normal order keeps the company over-receipt tolerance (`over_receipt_tolerance_percent`), and Purchasing publishes the usual [order event](../purchasing/README.md#order-events-v1) with the new `received_quantity` and any [`already_billed_quantity`](../purchasing/README.md#orders-already-partly-billed), which Finance Payables matches bills on. An opening order takes up to twice its ordered quantity, the most Purchasing records, and publishes no order event.
- **Opening orders take only opening receipts.** A normal receipt on an opening order is refused, because it would add stock that the opening balance already holds.
- **No stock and no posting.** Receiving records no `goods_received` event, and no `receipt_reversed` event when the receipt is reversed. `list_postings` leaves both out. Any other reader of `Receipt` or `LineReceipt` must check `opening` before it treats a receipt as a goods movement.
- **Own capability.** Receiving without stock can let a bill be matched and paid, so the write needs `supply-chain.receiving.opening-receipts.record`. Recording a new receipt also reads Purchasing (`supply-chain.purchasing.view`, or `supply-chain.purchasing.orders.receive` for a non-opening order), and accepted quantities also need `supply-chain.purchasing.orders.receive`. Reversal needs the same capabilities as any other receipt.
- **Safe to rerun.** `reference` is required and names the receipt in the previous system (at most 100 characters, unique in the company). The same reference with the same facts returns the first receipt with `already_recorded: true`, even after a reversal. The same reference with other facts is refused. To correct a receipt, reverse it and record it again under a new reference.
- **Date.** `received_on` is required and may be any past date, up to today where the company is.
- **Landed costs.** An opening receipt takes none, because Inventory holds no receipt to revalue.
- **Labels.** The list, the record page and History show "Opening receipt", or "Opening receipt reversal". The record page also shows the reference.

Migration `supply-chain-receiving-003-opening-receipts` adds `opening` and `opening_reference` to receipts. Existing receipts keep `opening = false`. PostgreSQL keeps both values fixed and the reference unique in the company.

## Transactions and retention

Receiving holds Core Company's writable lock before reading settings/receipt/order state. It owns one `MutationTransaction`; Purchasing's `receipt_source_on`, `order_receipt_state_on`, `record_receipt_in`, `reverse_receipt_in`, `notice_for_receipt_on`, `record_notice_receipt_in` and `reverse_notice_receipt_in` participate on that transaction, reauthorize and verify attribution. Receipt rows, order quantities/status/history, audit and outbox events commit together. A refusal or error rolls everything back, including a provisional reversal number. No sibling's private table is read or written.

Migration `supply-chain-receiving-001-receipts` creates receipts, receipt lines, receipt events and append-only settings. Receiving owns all six trigger functions. Company receipt numbers are gapless under the company lock. PostgreSQL freezes posted/cancelled receipts and their lines, keeps all receipt headers, prevents history/settings rewrites and truncation, allows only draft→posted/cancelled, and defers creation/transition-history enforcement until commit. Composite foreign keys reference only Receiving tables, except the landed cost supplier foreign keys to `supply_chain_purchasing_suppliers` (migration `002-landed-cost`); order and other supplier references are data, not schema dependencies. Tolerance and current Purchasing line membership are facade rules, not SQL constraints.

## Reads

- `list_receipts` sorts by number descending, with optional status/order filter and 1–500 limit (default 100). It includes lines in receipt-line order and empty history. `browse_receipts` searches number, order number, delivery order number (`supplier_reference`), opening reference or (where the caller also holds Purchasing `view`) supplier name or code, and returns one page (limit 1 to 100, offset 0 to 100,000,000) plus the count of every match. Single reads/writes also include history in event-ID order and derived original/reversal links.
- `list_postings(PostingQuery)` leaves out opening receipts and returns `{posting_id, posted_at, receipt}` ascending by posting-history ID, strictly after the cursor. The timestamp is that history row's database timestamp; nested history is empty. Omitted cursor starts at zero; explicitly supplied cursors must be positive. Receipt/outbox IDs are not cursors. Reversal links in old posting views can become populated later.
- `order_receipts`/`order_line_receipts` aggregate posted lines, including superseded order lines, adding normal and subtracting reversal accepted **and rejected** quantities. Contributions keep positive-direction quantities and sort by header posting timestamp then receipt ID. Latest contributing snapshots supply order facts. No matching line returns its supplied ID, null facts, zero quantities and no receipts; no matching order returns an empty list. These historical summaries intentionally return all contributions for the requested order/line, matching Bilimbi.

## Durable event contract, version 1

The captain's cross-domain event rule supersedes the original `supply_chain/receiving.line_receipts` port deliverable. No Receiving port is registered. Other containers subscribe through Base events and keep their own projection; they never call Receiving or read its tables.

| Name | Meaning |
| --- | --- |
| `supply_chain/receiving.goods_received` | One line of a normal receipt was posted; add accepted and rejected quantities. |
| `supply_chain/receiving.receipt_reversed` | One line of a reversal was posted; subtract both quantities. |

Each posting, except an [opening receipt](#opening-receipts) or its reversal, records one event **per line**, in line-number order, inside the business transaction, including rejected-only lines. This avoids applying Base's 100-member/64-KiB event bounds to a receipt's line count. Each event is independently applicable to an order-line projection. Subscribers requiring receipt-wide atomic visibility stage parts until `part_count` distinct parts exist; Base delivers individual events transactionally, not an entire posting at once.

- Subject: `order:<order_id>`. Both event types order together per tenant/publisher/order, across receipts and reversals. Ordering does not extend to another publisher.
- Key: `posting:<posting_id>:line:<line_number>`, unique per tenant/publisher, not the company-local receipt number. Use Base's event key for subscriber idempotency.
- Root payload: `company_id`, `posting_id`, `posted_at` (UTC ISO instant from history), `receipt_id`, `receipt_number`, `kind`, `order_id`, `order_number`, `supplier_id`, `reverses_receipt_id`, `reason`, `received_on` (ISO date), `supplier_reference`, `notes`, `part_index` (1-based line number), `part_count`, `line`.
- `line`: `id` (receipt-line ID), `line_number`, `order_line_id`, `order_line_number`, `description`, `unit`, `ordered_quantity`, `received_quantity`, `rejected_quantity`, `rejection_reason`. Decimals are strings; absent values are JSON null.
- Facts are immutable posting snapshots. They exclude actors and subsequently derived reversal links. A reversal carries its own line IDs and points to the original receipt; it does not retract the original outbox row.

## Pages and menu

Goods receipts (`supply_chain.receipts`, order 25) sits under Supply chain →
Warehouse. Landed costs (`supply_chain.landed_costs`, order 27, company-scoped)
sits directly under Supply chain. Service `supply_chain/receiving.pages` serves
receipt pages with `supply-chain.receiving.view` and cost pages with `supply-chain.receiving.landed-costs.view`. The pages use
the selected workplace and show a refusal or lost grant as a flash with
Bilimbi's wording.

In AI Connect, use `supply_chain.receiving.receipt.list` to find receipts
and `supply_chain.receiving.receipt.get` to open one with its lines,
history and reversal links. The receipt operations omit acquisition prices from line responses and posting previews. Internal receipt snapshots retain exact prices. Both reads require `supply-chain.receiving.view`.
Reading the tolerance and who set it through
`supply_chain.receiving.settings.get` also requires
`supply-chain.receiving.configuration.manage`.

To edit a draft, pass its `revision` from `receipt.get` as `expected_revision`
to `supply_chain.receiving.receipt.update`. Omit `lines` to keep them or supply
the complete replacement list. The order and attached files stay with the receipt.

When creating a draft in AI Connect, omit `received_on` to use today's date
where the company is. To post, open the draft receipt with Purchasing `orders.receive` or `view` and copy
`posting_revision` into `expected_revision`. If the draft, order or
tolerance version for accepted quantities changes before you commit,
open the draft again and review the current revision. See the
[shared write requirements](../README.md#mount).

| Page | Path | Bilimbi | Does |
| --- | --- | --- | --- |
| Goods receipts | `/supply-chain/receipts` | `ReceiptsLive` | status tabs (`?status=`, `all` by default), the receipts FlexTable searched and paged in SQL (number, order, supplier or delivery order number; 25, 50 or 100; newest number first; supplier and delivery order number columns), Receive goods for `receipts.manage`, and the Over-receipt tolerance form for `configuration.manage` |
| Receive goods | `/supply-chain/receive` | `ReceiveLive` | lists sent and partially received orders newest first across companies. Search by number, reference, supplier name or code. The address keeps search, sort and page. Tap an order to open the receipt form (`?order=<id>`, a read). The form shows each current line's ordered, received-so-far and outstanding quantities, and saves a draft from the accepted and rejected quantities and rejection reasons; rows with neither quantity are left out. Selecting a new order starts a fresh form with each positive outstanding quantity in **Accepted**. With nothing to choose it says "No orders to receive" and, only where the reader also holds Purchasing `view` in the active company, offers **View purchase orders** (the unfiltered list for the active company); otherwise it suggests asking Purchasing to check sending or release. A search with no match offers **Clear search** first. No company to receive for and an order list that could not be read each get their own sentence, and none confirms that a restricted order exists |
| Goods receipt | `/supply-chain/receipts/{id}` | `ReceiptLive` | header, facts (order, original and reversal links, actors, posted time), the lines and history FlexTables (`lines_`/`history_` sort names), **Edit** (draft, `manage` with Purchasing `view` or `orders.receive`, starting with saved quantities), Post (draft, `post-receipt`; accepted quantity also needs `orders.receive`), Cancel with a reason (draft, `manage`) and Reverse with a reason (unreversed posted original, `post-receipt`; accepted quantity also needs `orders.receive`), plus any registered `EMBEDS` contributions for `EmbedContext::Record { kind: "supply_chain/receiving.receipt" }` admitted for the viewer (`Access`): `slot: "record.receiving_receipt.actions"` mounts inside the header actions via `LivePanelAnchor`, and other slots mount below the history section via `LivePanelStack` (receiving `id`, `company_id`, `kind`, `status`, and `panel` in `request.path`) |

- The goods receipts list is a FlexTable with column settings, row height, compact rows, search and SQL paging. A compact row drops the quieter second line. Detail grids on one receipt still sort in memory.
- Choosing an order opens the form at its own address; the receive page reads Purchasing's facade under the same scope, so listing receivable orders needs Purchasing `orders.receive` or `view`. A refused draft says why and keeps the values entered; a saved one navigates to its page with "Goods receipt N saved as a draft.".
- Post, Cancel and Reverse wait for the shared confirmation dialog, which holds the action and reason on the server and rechecks the capability when confirmed. A refusal keeps that dialog and the typed reason. Posting or reversing accepted quantity without `orders.receive` explains the missing permission and hides Post or Reverse. A reversal navigates to the new reversal receipt with Bilimbi's flash. Final receipts show the final-status sentence; readers holding neither write capability see the withheld-control sentence; a missing or other-company receipt shows the unavailable state.

## Proof

`fixtures/walkthrough` exercises the facade against a disposable migrated PostgreSQL 18 database, including refusal/rollback, tolerance, reversal, cursor, summary, authorization and SQL retention cases. There are no unit tests. The release gate is the pinned Platform's `scripts/domain-ci.sh`.

Receipt forms retain every submitted line and pass complete text and tolerance values to the shared operations for validation. The line grid scrolls within the form at phone widths. The walkthrough leaves an additional sent order with 200 lines (`SU1 large receipt`) to verify browser submission beyond 512 controls without omitting lines.

Run `BILIBI_ENV=development cargo run -p bilibi-supply-chain-walkthrough --bin receive-picker` against a fresh disposable database for the Receive goods proof (access denial, receipt-only hint, opening-order exclusion, active-company order list link, search miss and clearing, stale direct link, partial and full receipt, newest-first paging, return to search, search past 50 orders and company isolation; set `RECEIVE_PICKER_LEAVE=list` to leave the order list link enabled or `RECEIVE_PICKER_LEAVE=orders` for a receiver with sent and partly received orders).

Run the disposable walkthrough with `BILIBI_ENV=development`; it applies the same documented development step-up setting as the web host when assigning fixture roles. Other environments keep the Platform enforcement. This affects only the example crate.

All routes and menu pages declare company scope. Switching desks reloads their lists for the selected workplace; every operation rechecks desk access and its existing capability.

## Landed costs

Landed costs allocate freight, handling and similar charges onto one or more posted, unreversed normal goods receipts (excluding [opening receipts](#opening-receipts)) so item valuation and downstream accounting include them.

- **Receipt snapshots (migration `002-landed-cost`):** Receipts snapshot the order's `currency_code` on the header and each line's `unit_price` and optional `unit_weight` (overridable on the receipt line).
- **Facade:** `list_landed_costs` (`LandedCostQuery` with `status`, `receipt_id`, `limit`), `get_landed_cost`, `receipt_landed_summaries` (`landed-costs.view`), `create_landed_cost`, `cancel_landed_cost` (`landed-costs.manage`), `post_landed_cost`, `reverse_landed_cost` (`landed-costs.post-receipt`). On upgrade assign these separate grants to cost specialists. Include receipt `view` to select receipts and purchasing `view` to validate suppliers. `create_landed_cost` validates any header or charge `supplier_id` against the company via `Purchasing::get_supplier_on`, matching the composite foreign key to `supply_chain_purchasing_suppliers` in migration `002-landed-cost`.
- **Allocation & multi-currency:** Each charge carries its own `currency_code`, `amount` (> 0, with no more decimals than its currency) and `allocation_method` (`value`, `quantity`, or `weight`). The allocation currency must have at most 4 `minor_units` (matching `numeric(20, 4)`). Posting converts every charge (and any foreign-currency receipt line value for `value` allocation, which is received quantity times unit price rounded to the receipt currency first) into the landed cost's allocation currency on `effective_on` via Core Currency (`bilibi_currency::Currencies::convert`, refusing `NoRate` cleanly). Allocations round to the allocation currency's minor units using the largest-remainder (Hamilton) method (tie-broken by largest basis, then lowest `receipt_line_id`) so every allocated line amount is non-negative and sums exactly to each converted charge.
- **Immutability & reversal:** Posted landed costs and their allocations are immutable (enforced by PostgreSQL triggers). A posted receipt with active landed costs cannot be reversed (`Refusal::ReceiptHasLandedCosts`) until those landed costs are reversed. Reversing a landed cost posts a numbered reversal record once (`Refusal::LandedCostAlreadyReversed` on repeat; `Refusal::LandedCostReversalNotReversible` if reversing a reversal).
- **Durable events v1:**
  - `supply_chain/receiving.landed_cost_posted` (version 1)
  - `supply_chain/receiving.landed_cost_reversed` (version 1)
  - Emitted one event per allocated receipt line on subject `order:<order_id>` in the same `MutationTransaction`, with key `landed_cost_posting:<posting_id>:receipt_line:<receipt_line_id>` and payload carrying `company_id`, `posting_id`, `posted_at`, `landed_cost_id`, `landed_cost_number`, `kind`, `reverses_landed_cost_id`, `reason`, `effective_on`, `currency_code`, `supplier_id`, `reference`, `receipt_id`, `receipt_number`, `order_id`, `order_number`, `order_line_id`, `receipt_line_id`, `received_quantity`, `allocated_amount`, `unit_cost_delta`, `charges` breakdown, `part_index`, and `part_count`.
- **Pages & AI Connect:** **Landed costs** (`/supply-chain/landed-costs`) and `/supply-chain/landed-costs/{id}` share the reviewed operations `supply_chain.receiving.landed_cost.list`, `.get`, `.create`, `.post`, `.cancel` and `.reverse`. Posted, unreversed normal goods receipts link directly to `/supply-chain/landed-costs?receipt={id}` (opening the draft modal with that receipt pre-selected, when the viewer holds `landed-costs.view` and `landed-costs.manage`) and display net allocated landed costs in their Details card (when the viewer holds `landed-costs.view`).
