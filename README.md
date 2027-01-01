# bilibi-dom-supply-chain

Supply Chain Domain for [Bilibi](https://github.com/BelimbingProject/bilibi):
buying through to delivery, ported with UI parity from Bilimbi's
[b-dom-supply-chain](https://github.com/BelimbingProject/b-dom-supply-chain). It is
one optional, independently versioned repository that an adopter mounts into a
Bilibi checkout; it does not build on its own.

| Module | Descriptor ID | Crate | Owns |
| --- | --- | --- | --- |
| [`purchasing/`](purchasing/README.md) | `supply_chain/purchasing` | `bilibi-supply-chain-purchasing` | each company's suppliers, tax codes, supplier price agreements, purchase requests and purchase orders with lines, approval, amendments, goods received, purchase returns and an audited status history; opt-in custom fields on requests and orders; the `supply_chain/purchasing.order_line` port; the Suppliers, Purchase requests, Purchase orders, Price agreements, Purchase returns and order detail pages, Delivery notices, and the supplier and forwarder portal pages |
| [`receiving/`](receiving/README.md) | `supply_chain/receiving` | `bilibi-supply-chain-receiving` | goods receipt drafts, posting, cancellation and reversal, tolerance, immutable line snapshots, net summaries, landed cost allocations and durable line events |
| [`warehouse/`](warehouse/README.md) | `supply_chain/warehouse` | `bilibi-supply-chain-warehouse` | two-step inter-warehouse transfer orders through an in-transit location, partial shipments with per-line lot allocations, partial receipts, short-close transit variance, outbound picking lists and multi-package packing lists with PDF printing, confirmed sales order intake, durable v1 transfer and `packing_completed` events, and the Transfer orders, Picking lists and Packing lists pages |

Other Supply Chain modules read and write
purchasing records only through `bilibi_supply_chain_purchasing::Purchasing`,
the module's facade; none reads its tables. Receiving and Purchasing share one mutation transaction when posting or reversing goods, including audit and Base domain events. Cross-domain receipt consumers subscribe to the versioned events documented in `receiving/README.md`; no Receiving port is registered, following the captain's event rule.

Purchasing publishes v1 `supply_chain/purchasing.order_approved`, `order_amended` and `order_status_changed` facts on subject `order:<id>` in those same mutation transactions. The [order event contract](purchasing/README.md#order-events-v1) covers exact decimal line snapshots, superseded generations, bounded parts and delivery ordering for Finance Payables' own three-way-match projection. The legacy order-line port stays compatible for same-domain callers; cross-domain consumers use events. It also publishes v1 `supplier_registered`, `supplier_deactivated` and `supplier_reactivated` facts on subject `supplier:<id>` ([supplier status events](purchasing/README.md#supplier-status-events-v1)).

Warehouse (`supply_chain/warehouse`) keeps its own schema independent of Purchasing and Receiving, subscribes to Commerce `order_confirmed` and `order_status_changed` v1 and v2 events for picking intake, and publishes the versioned `shipment_shipped`, `receipt_received`, `order_closed` and `packing_completed` events documented in [`warehouse/README.md`](warehouse/README.md#durable-event-contract-version-1).

## Mount

Clone this repository into a Bilibi checkout at `apps/domains/supply_chain`
(a real nested checkout, never a symlink) and work from the Bilibi root:

```sh
git clone https://github.com/BelimbingProject/bilibi-dom-supply-chain.git apps/domains/supply_chain
python3 scripts/discover-modules.py
cargo run -p bilibi-web -- migrate
```

Bilibi discovers the mounted container from `bilibi.container.toml`; no list
names it. Removing the folder removes Supply Chain's code from the next build
and keeps its data: the migration ledger keeps the applied versions, and a
remount replays nothing. The mount rules are in Bilibi's
`apps/domains/AGENTS.md`. Commit and push only inside this repository; the
Platform's `apps/domains/Cargo.toml`, `apps/domains/src/lib.rs` and
`Cargo.lock` change while mounted and are never committed there.

After migration and role reconciliation, assign [Supply Chain jobs](purchasing/README.md#upgrade-and-assignment)
to the people who need them. Staff grants no Supply Chain access. The menu
uses `supply-chain.purchasing.requests.view` for Purchase requests and
`supply-chain.purchasing.view` for other Purchasing pages. Goods receipts,
Landed costs and Warehouse pages have separate read grants. Tenant Owner
holds every staff Purchasing, Receiving and Warehouse capability. The
portal roles hold the portal-audience ones.

Suppliers and freight forwarders sign in to the [delivery portal](purchasing/README.md#delivery-portal). A submitted delivery notice publishes v1 `supply_chain/purchasing.delivery_notice_submitted` on subject `delivery_notice:<id>` and tells the receiving team ([contract](purchasing/README.md#delivery-notice-submitted-v1)); receipts against the order [close it or show what is still to come](purchasing/README.md#goods-received-against-a-notice).

Browser writes and AI Connect use the same operations through Bilibi's plan service. Each write requires permission to view the page and to perform the action. The operations declare no additional action-specific 2FA requirement. The audit trail records the operation keys, including when one plan writes to both modules. AI Connect can discover the available operations and their input schemas through `/api/v1` or `/mcp`. See [Purchasing](purchasing/README.md#pages-and-menu), [Receiving](receiving/README.md#pages-and-menu) and [Warehouse](warehouse/README.md#pages-menu-and-ai-connect) for their review steps.

## Pages

| Page | Path | Does |
| --- | --- | --- |
| Suppliers | `/supply-chain/suppliers` | the company's suppliers and tax codes in FlexTables, the add forms, Deactivate/Activate, Link vendor for a supplier with no Core party |
| Purchase requests | `/supply-chain/purchase-requests` | status tabs, the draft form (up to 200 lines), confirm or send for approval, cancel (each confirmed) and Create order |
| Purchase request | `/supply-chain/purchase-requests/{id}` | one request, its lines and its custom field values; confirm or send for approval, cancel and Create order; search, the request number and a notification open this page |
| Purchase orders | `/supply-chain/purchase-orders` | status tabs, the draft form (up to 200 lines) and the orders FlexTable |
| Purchase order | `/supply-chain/purchase-orders/{id}` | current lines, totals, status history, amendments, custom field values, reviewed amendment form, confirm or send for approval, open the Workflow approval, email supplier, mark sent, receive goods when the order is sent or partially received, close and cancel, and Return goods when the order is partially received or closed |
| Price agreements | `/supply-chain/price-agreements` | effective-dated unit prices and the active switch |
| Purchase returns | `/supply-chain/purchase-returns` | [return received goods](purchasing/README.md#pages-and-menu) |
| Delivery notices | `/supply-chain/delivery-notices` | forwarders and suppliers' advance shipping notices, each linked to its own page |
| Delivery notice | `/supply-chain/delivery-notices/{id}` | one notice: supplier, order, delivery order number, note, each item's progress ("300 of 500 kg") and what is still to come, delivery documents, freight bills; accept or reject, assign a forwarder, and **Receive** to start a goods receipt against it |
| Transfer orders | `/supply-chain/transfer-orders` | Transfer orders and In transit tabs, create draft modal and default in-transit location modal |
| Transfer order | `/supply-chain/transfer-orders/{id}` | order facts, edit draft, partial shipments with lot splits, partial receipts, cancel, short-close and status history |
| Picking lists | `/supply-chain/picking-lists` | Picking lists and Confirmed sales orders tabs, create draft modal and default picking location modal |
| Picking list | `/supply-chain/picking-lists/{id}` | order facts, bin-sequenced pick lines, lot-allocated partial/short picks, create packing list modal, edit draft, cancel and status history |
| Packing lists | `/supply-chain/packing-lists` | status tabs, search, company filter and packing lists FlexTable |
| Packing list | `/supply-chain/packing-lists/{id}` | packages with weights and dimensions, packed lot items, edit shipping details, edit packages, complete packing, cancel, status history and PDF print (`/supply-chain/packing-lists/{id}/pdf`) |

A page that edits saved records has **History** in the title row, once there
is a change to show, for whoever may edit there; audit permission opens it too.
The list pages show the changes to the records updated most recently.
Suppliers and forwarders do not get History on the supplier and forwarder
pages, because the Platform shows History to staff only.

Details are in
[`purchasing/README.md`](purchasing/README.md#pages-and-menu) and
[`warehouse/README.md`](warehouse/README.md#pages-menu-and-ai-connect).

## Walkthrough

Proofs never use a seeded database. `fixtures/walkthrough` is an example-only
crate: against a freshly created disposable database it migrates the composed
app, installs the Platform walkthrough fixture (its tenants, accounts and
companies), gives `manager@example.test` the Tenant Owner role, and through
the Purchasing facade creates Company 001's first suppliers and tax codes,
changes and deactivates them, walks three purchase requests through
draft, update, confirm and cancel, orders the approved one,
prices, submits, returns, approves and sends the order, records and reverses
goods received until it closes, amends a second order, and reads an order
line through the `supply_chain/purchasing.order_line` port (the grant-all
`admin@example.test` approves the order the manager submitted). The same run then
saves supplier price agreements, fills a blank order-line price from the
matching agreement, keeps a typed price, posts a purchase return of received
goods in one step, and stores opt-in custom fields on a request and an order.
It prints the refusals beside the writes (a taken code, a broken rule, a missing grant, an
order decided by its own submitter, an inactive supplier, an
over-receipt, a transition that no longer applies) and shows PostgreSQL
refusing a change to an approved request, a closed order, their lines or
their history, and a transition without a history row. It also has the
admin confirm two more requests, Forklift service and Pallet wrap, which stay approved for the browser.

The same fixture also runs the H7 amendment operation through the registry and plan services. It checks that preview leaves records unchanged and that amendment requires view access. It covers header and line changes, sent orders, retries, revoked grants and field errors. Changed tax rates appear in a fresh preview, and a second amendment of the same order in one plan rolls back both writes. The parity walkthrough saves one supplier from a browser session and another from an AI Connect connection, compares their saved values and audit history, and checks a plan that also writes Receiving tolerance. Session credentials are never printed.

The [purchase-return walkthrough](fixtures/walkthrough/src/return_review.rs)
exercises direct posting, Workflow review, stale previews, quantity
reservations after receipt corrections and rule withdrawal, and the multi-line
return form (including under a published approval rule).

The S5 continuation uses the Receiving facade for mixed accepted/rejected deliveries, draft replacement, cancellation, posting and reversal; exact decimal inputs, tolerance boundaries and changes between draft and post; competing concurrent deliveries; revoked grants, tenant/company isolation, impersonation and archived companies; net summaries and posting cursors. It forces a late outbox failure and a Purchasing reversal refusal to verify rollback of business records, history, audit and events. A 101-line Unicode receipt proves bounded, complete per-line events without imposing a receipt line limit. SQL probes verify retained evidence cannot be rewritten, deleted or truncated.

The S7 continuation prints the Purchasing outbox after approval, header-only and changed-line amendments, reapproval, sending and closing; checks retained/superseded facts, empty-line cancellation, receipt close/reopen snapshots and unchanged-status receipt/return snapshots; and forces both a later-part insert failure and an application-level idempotency conflict to show that order, history, audit and outbox roll back together even if a caller catches the error and attempts commit. The existing H7 and S5 continuations also exercise order publication from real agent plans and Receiving-owned transactions. All fixture data stays in the disposable walkthrough database.

The same run then runs the delivery portal proof: two supplier customer
accounts are affiliated with two supplier companies, and through the
Purchasing facade one reads its own order and manages its partial delivery
notice and four PDF delivery documents (delivery note, packing list, shipping
document and certificate of analysis, including replacing one and downloading
each after submission as supplier and staff) while the other is refused on
every one of them; an over-ship, non-PDF upload, quarantined PDF on submission,
post-submit replacement and a deactivated supplier's stale scope are refused,
submission keeps the four PDFs as submitted evidence and still commits when
nobody live may approve or receive. A further notice is refused submission
without its delivery order number, submitted without its delivery note,
publishes exactly one `delivery_notice_submitted` event and tells staff with a
link to its own address; a part receipt shows 4 of 10 arrived, the late
delivery note is taken once, the rest closes the notice as received, and a
reversal reopens it with no second event. Order approvers who work in
the buying company are notified of submitted delivery notices, submitted freight
bills and orders that need confirmation. A forwarder then drafts, edits
and submits a freight bill, staff reject it without a reason (refused) and with
one, the decided bill is no longer editable, and a second bill and an extra
notice are accepted even with inactive creator accounts. It uses only
Purchasing and Core services, so it runs the same in a composed checkout and
with only this Domain mounted. It ends with the supplier-link proof: a second buying
company links an existing Core vendor with `create_supplier_for_party` without
creating a duplicate Core company, a repeated call returns the same supplier
without recording an audit change, a missing capability, an archived buying
company, an archived vendor with an existing relationship and non-positive
party IDs are refused, and `create_supplier` still creates its own Core
company. It then links a supplier that has no Core party to a vendor, taking it
from an unused duplicate, and checks that the supplier's open order is sent the
party and stays unchanged. A missing capability, an already linked supplier and
a vendor on a supplier with orders or a landed cost are refused.

Run `BILIBI_ENV=development cargo run -p bilibi-supply-chain-walkthrough --bin order-email` on a fresh disposable database with a private empty `BILIBI_MAIL_DIR` and no SMTP configuration. It checks an AI Connect preview, a changed address, a changed Reply-To display name, creator Reply-To fallback gated by current company desk and Purchasing order access (including loss of access before dispatch), a duplicate submission, an email whose outcome is unknown, that the supplier gets exactly one email in the development mailbox with its Reply-To set to the sender's work email, and the sent order. It leaves approved orders for browser checks.

The four-decimal price proof (`fixtures/walkthrough/src/fine_prices.rs`) takes a unit price of 0.0125 through a price agreement, a request, an order created and amended by the agent operations, the order event, a posted receipt and a return, and checks that each keeps it exactly and that a fifth decimal is refused.

The supplier status proof (`fixtures/walkthrough/src/supplier_status.rs`) deactivates and reactivates a supplier from the Suppliers page and from reviewed plans. It checks that each change of `active` records one `supplier_deactivated` or `supplier_reactivated` event with a key of its own, that a preview and a save that leaves `active` alone record none, and that a supplier created inactive records its registration and then one deactivation. The supplier link proof checks the deactivation of a duplicate that gives up its vendor, and that linking records the registration before any status event, including a deactivation for every supplier linked inactive.

The stale page proof (`fixtures/walkthrough/src/stale_pages.rs`) opens two pages on the same supplier, tax code, forwarder and price agreement. One presses Activate, Deactivate or the on/off switch; the other, drawn before that change, presses the same control, before and after its server side reads the list again. It checks that each stale press is refused with a sentence saying the record is already in that state, writes nothing and, for a supplier, records no status event.

The rounded money proof (`fixtures/walkthrough/src/rounding.rs`) checks that line, tax and total figures follow each currency's decimals on an order, the order-line port, an amendment preview, a request's approval estimate and a landed cost's value basis, and that a typed amount with too many decimals is refused.

The opening order proof (`fixtures/walkthrough/src/opening_orders.rs`) records a finished order through the facade, on its own and in the transaction of a loader. It checks that no reviewed operation records one, that one person takes it to sent and is named in History, that no event is recorded for it or its receipts, that a rerun returns the first order, that receipts up to twice the ordered quantity close it while over twice is refused, that the list, order page and History carry the label, that it is never overdue or offered for receiving, and that an amendment, a normal receipt, a purchase return, a changed rerun, a blank price and a user without the capability are refused.

The opening receipt proof (`fixtures/walkthrough/src/opening_receipts.rs`) records past receipts through the facade. It checks that they count on the order and in the order event, that Receiving records no event for them or for a reversal, that a rerun returns the first receipt, that the list, record page and History carry the label, and that an over-receipt, a future date, a changed rerun, a landed cost and a user without the capability are refused.

The price-limit proof follows: a price agreement with a maximum quantity (exclusive) applies below, not at or above, its ceiling; one without a ceiling applies as before; an invalid ceiling is refused; 1 to 100 and 100 upward are tiers that do not overlap, and with tiers from 1 and from 50 up to 150 a quantity of 60 takes the 50 tier and 200 the 1 tier; and `list_price_agreements_after` reads 1,100 synthetic rows once each in pages of 500 and of 7, refuses a user without view capability and never returns another company's rows.

The Warehouse walkthrough (`fixtures/walkthrough/src/warehouse.rs`, `fixtures/walkthrough/src/warehouse_picking.rs` and `fixtures/walkthrough/src/warehouse_lots.rs`, runnable standalone with `BILIBI_ENV=development cargo run -p bilibi-supply-chain-walkthrough --bin warehouse`) checks viewer access denial, default and draft-overridden in-transit location resolution, partial shipments with per-line lot splits, partial receipts, short-close transit variance with SQL commit enforcement, v1 `base_events` emission, SQL retention triggers, and AI Connect plan preview, commit, and stale `expected_revision` conflict handling, plus outbound default picking location configuration, bin-ordered pick sequencing, lot-allocated partial and short picks, multi-package packing lists with weights and dimensions, live-page lot-split picking, package grouping/splitting, shipping-detail edits and completion review, `packing_list.complete` plan parity, and `packing_completed` v1 events, leaving an open in-transit order, a draft transfer order, an in-progress picking list and two ready-to-pick lists for browser checks. Its picking and packing list print steps need a Chromium executable: a `chromium` on `PATH`, or `WALKTHROUGH_CHROMIUM` set to its absolute path.

```sh
createdb -h 127.0.0.1 -p 5438 -U bilibi bilibi_sc_walkthrough
export DATABASE_URL=postgres://bilibi:bilibi@127.0.0.1:5438/bilibi_sc_walkthrough
# Development mode skips the step-up check when the fixture assigns roles.
export BILIBI_ENV=development
# Base Media uses a 64-hex-character signing key; use the same key for the web run.
export BILIBI_MEDIA_SIGNING_KEY=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
cargo run -p bilibi-supply-chain-walkthrough
APP_ORIGIN=http://localhost:3000 cargo run -p bilibi-web -- run
```

Sign in at <http://localhost:3000> as `manager@example.test` (password
`bilibi-dev`): the sidebar shows the Supply chain menu with Purchase requests, Purchase orders, Price agreements, Purchase returns, Landed costs, Suppliers, Delivery notices and the Warehouse group (Goods receipts, Transfer orders, Picking lists and Packing lists).
On Suppliers, add a supplier or tax code, repeat a code (refused), and
deactivate one. On Purchase requests, save a draft with lines in Company 001,
open **Actions** and choose **Send for approval**. Open the Workflow approval
to see the stages that apply under the walkthrough's published rule. To try
**Create order**, open **Actions** on the already approved Forklift service or
Pallet wrap request and draft the order with an active supplier and a currency. Cancel a draft order, switch the
status tabs, sort a column and try the compact rows. On Purchase orders, save a draft with an active supplier, currency and line, open its detail and confirm it. With no purchase-order approval rule published, that confirms the order. Then email it to the supplier, mark it sent if sent outside Bilibi, close it with a reason, or cancel an order without receipts. Every transition waits for confirmation. Open the amended fixture order to inspect the replacement lines and amendment history. On Transfer orders, open the `In transit` tab to inspect open shipments by lot, open `ROAD-402` to ship or receive against it or close it with a reason, and open `RETURN-DRAFT` to edit or cancel a draft. On Picking lists and Packing lists, open `OUTBOUND-WAVE-2` to confirm the remaining pick or pack it, and open `OUTBOUND-WAVE-1` or its packing list to inspect the packed packages and download the PDF.
`viewer@example.test` holds no Supply Chain capability: no Supply chain menu,
and every Purchasing and Warehouse page answers 403.

The History proof (`fixtures/walkthrough/src/history.rs`) changes a record on
each editable page and reads History as an editor without audit permission, a
view-only person, an auditor, an editor in another company and one in another
tenant. Run `BILIBI_ENV=development cargo run -p
bilibi-supply-chain-walkthrough --bin history` on a fresh disposable database.

## Checks

The gate is the Platform's `scripts/domain-ci.sh`,
run from the Bilibi root with this repository mounted and `DATABASE_URL`
naming an empty PostgreSQL 18 database: discovery, the committed CSS, the
mounted `Cargo.lock` pin, `cargo fmt`, `cargo clippy -D warnings`, the locked
release build, `migrate`, `seed-production`, and a boot that answers `/`.

## CI

`.github/workflows/ci.yml` is Bilibi's reference Domain workflow
(`docs/domain-ci/ci.yml`) with the container ID and `beside: domains/commerce`
set so mounted CI builds alongside Commerce. It checks out Bilibi at
the revision in [`.github/bilibi-revision`](.github/bilibi-revision), moves
this repository to `apps/domains/supply_chain`, runs `scripts/domain-ci.sh`
and verifies the gates left this repository unchanged. Bump that revision to
build against a newer Platform.

The workflow also builds and runs the main Supply Chain walkthrough after the
gates, on a fresh `supply_chain_walkthrough` database of its own, with
`BILIBI_ENV=development` and `WALKTHROUGH_CHROMIUM` set to the runner's
Google Chrome for the picking-list PDF step. The other binaries in
`fixtures/walkthrough` keep their focused manual commands described above.

## Naming

Optional Bilibi repositories are named `bilibi-<role>-<id>`: `bilibi-` for
the Platform, `dom-` for a Domain. The mount folder is the container ID with
hyphens as underscores, so `bilibi-dom-supply-chain` mounts at
`apps/domains/supply_chain`, and its crates are
`bilibi-supply-chain-<module>`.

## License

[MIT](LICENSE).

## File length

CI warns about a Rust file over 800 lines that is new or got longer in your pull request. It fails only when the pull request body gives no reason for a listed file.

- Under `## File length` in the pull request body, add one line per listed file: `<path>: keep: <reason>` or `<path>: split: <what was split along which responsibility>`.
- Split by responsibility (one screen, one job), never by line count and never into `part1`/`part2`.
- Run `python3 scripts/file-length-ratchet.py` to see the list locally; it compares your branch with `origin/main`.
- Files under `fixtures/`, `examples/`, `migrations/` and `generated/` are skipped.
- CI runs it as `.github/workflows/file-length.yml`; editing the body re-runs it. The same script is copied unchanged from the Bilibi Platform into every Bilibi repository.

## Rerunning failed PR jobs

The author of an open pull request can comment `/rerun-failed RUN_ID`, replacing
`RUN_ID` with the number in the failed workflow run's URL. The run must be a
pull-request workflow for the PR's current head; GitHub limits reruns to 30 days.
The command reruns the failed jobs and their dependent jobs.
