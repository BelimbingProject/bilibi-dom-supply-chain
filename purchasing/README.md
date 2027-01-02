# Purchasing

Module ID: `supply_chain/purchasing`, crate `bilibi-supply-chain-purchasing`.
A company's suppliers and tax codes, its purchase requests and purchase
orders (approval, amendments, goods received and purchase returns), its
supplier price agreements, and opt-in custom fields on requests and orders.
Pages are [below](#pages-and-menu). Other Supply Chain modules read and write
through this module's facade; none of them reads its tables. This README is the
owner contract; the Bilimbi source it ports is
[`purchasing/docs/README.md`](https://github.com/BelimbingProject/b-dom-supply-chain/blob/main/purchasing/docs/README.md).

## Public API

Resolve `Purchasing` from the registry as `supply_chain/purchasing.purchasing`
(`bilibi_supply_chain_purchasing::SERVICE`) and call it with the sealed
`Scope` you were handed and an explicit company ID. Results are typed
records; the schema is private.

| Function | Capability | Does |
| --- | --- | --- |
| `list_suppliers` | `supply-chain.purchasing.view` | The company's suppliers by code; `active_only` keeps active ones |
| `browse_suppliers` | `supply-chain.purchasing.view` | One page of suppliers plus the count. Search matches name or code; sort follows the list columns. Inactive suppliers are included. `list_suppliers` stays uncut |
| `get_supplier` | `supply-chain.purchasing.view` | One supplier, or `None` |
| `create_supplier` | `supply-chain.purchasing.suppliers.manage` | Adds a supplier (`code`, `name`, contact and address facts), creating its Core company |
| `create_supplier_for_party` | `supply-chain.purchasing.suppliers.manage` | Adds a supplier bound to an existing Core company (`party_id`); returns the existing supplier when that company is already linked in the buying company |
| `update_supplier` | `supply-chain.purchasing.suppliers.manage` | Changes the given details or `active` flag, or links an unlinked supplier to a Core vendor (`SupplierChanges`); the code never changes |
| `list_tax_codes` | `supply-chain.purchasing.view` | The company's tax codes by code: `code`, `name`, `rate` (a percentage), `active` |
| `get_tax_code` | `supply-chain.purchasing.view` | One tax code of the company, or `None` |
| `browse_tax_codes` | `supply-chain.purchasing.view` | One page of tax codes plus the count. Search matches code or name; sort follows the list columns. Inactive tax codes are included. `list_tax_codes` stays uncut |
| `create_tax_code` | `supply-chain.purchasing.configuration.manage` | Adds a tax code |
| `update_tax_code` | `supply-chain.purchasing.configuration.manage` | Changes the given `name`, `rate` or `active` flag (`TaxCodeChanges`) |
| `list_requests` | `supply-chain.purchasing.requests.view` | Requests with their lines, newest number first; `RequestQuery` takes a status and a `limit` (1 to 500, default 100; outside is `Error::Invalid`) |
| `get_request` | `supply-chain.purchasing.requests.view` | One request with its lines and history (oldest first), or `None` |
| `create_request` | `supply-chain.purchasing.requests.manage` | A draft: `title`, optional `justification`, `needed_on`, `currency_code`, `category`, lines (with optional `estimated_unit_price`), and an optional `custom_fields` patch for `purchase_request` |
| `update_request` | `supply-chain.purchasing.requests.manage` | Changes a draft's given fields (`RequestChanges`); `lines`, when given, replaces every line. An empty `custom_fields` patch keeps the stored object |
| `submit_request` | `supply-chain.purchasing.requests.manage` | Confirms a draft, or a submitted request not yet in Workflow, directly when the company has no published purchase-request approval rule, or submits it to `base/workflow` when a rule is published; needs a line |
| `cancel_request` | `supply-chain.purchasing.requests.manage` | Draft, submitted or approved to cancelled, reason required; refused with `ManagedByWorkflow` while submitted in Workflow approval |
| `list_orders` | `supply-chain.purchasing.view` | Orders with their current lines and totals, newest number first; `OrderQuery` takes a status, a `supplier_id` and a `limit` (1 to 500, default 100) |
| `get_order` | `supply-chain.purchasing.view` | One order with supplier, current lines, totals, history and amendments, or `None` |
| `find_order_by_number` | `supply-chain.purchasing.view` | The order with that number in the company, as `get_order` returns it |
| `get_order_line` | `supply-chain.purchasing.view` | One current or superseded line with its order's ID, number, status, supplier and currency (`OrderLineFacts`), or `None` |
| `create_order` | `supply-chain.purchasing.orders.manage` | A draft: `supplier_id`, `currency_code`, optional `reference`, `notes`, `deliver_to`, `expected_on`, lines (with optional `unit_weight`, `requested_on` and `confirmed_on`), optional expected `charges`, and an optional `custom_fields` patch for `purchase_order`. A blank line price is filled from an active agreement |
| `record_opening_order` | `supply-chain.purchasing.opening-orders.record` | An order that finished before the company started here, sent in one step; see [Opening orders](#opening-orders) |
| `create_order_from_request` | `supply-chain.purchasing.orders.manage` | A draft from an approved request. Omit `lines` to use supplier agreements first, then estimates. The order's `custom_fields` start empty |
| `update_order` | `supply-chain.purchasing.orders.manage` | Changes a draft's given fields (`OrderChanges`); `lines`, when given, replaces every line. An empty `custom_fields` patch keeps the stored object |
| `submit_order` | `supply-chain.purchasing.orders.manage` | Confirms a draft directly when the company has no published purchase-order approval rule, or submits it to Workflow when a rule is published; needs a line and an active supplier |
| `send_order` | `supply-chain.purchasing.orders.manage` | Approved to sent |
| `close_order` | `supply-chain.purchasing.orders.manage` | Sent or partially received to closed, reason required |
| `cancel_order` | `orders.cancel` with `orders.approve` after an approver decision, otherwise with `orders.manage` | Cancel an open order with a reason. Pending Workflow decisions and received goods prevent cancellation. |
| `amend_order` | `supply-chain.purchasing.orders.manage` | An approved, sent or returned amended order's amendment: reason, replacement lines, header facts |
| `record_receipt` | `supply-chain.purchasing.orders.receive` | Goods received against current lines, within a stated tolerance |
| `reverse_receipt` | `supply-chain.purchasing.orders.receive` | Goods taken back from current lines, reason required |
| `list_price_agreements` | `supply-chain.purchasing.view` | Agreements, optionally for one supplier, newest effective date first within a supplier, item, currency and minimum quantity. `limit` 0 uses 100; any other value is clamped to 1 to 500. First page of `list_price_agreements_after` |
| `list_price_agreements_after` | `supply-chain.purchasing.view` | The same list, one page after `after_id` (the last row's `id` of the previous page; `None` for the first). A page shorter than the effective limit (100 when `limit` is 0, else clamped to 1 to 500) is the last. An id that is not an agreement of this company (and supplier, when given) is not found |
| `get_price_agreement` | `supply-chain.purchasing.view` | One agreement, or `None` |
| `quote_price` | `supply-chain.purchasing.view` | The unit price a blank order line would store, or `None`. Currency, the item reference, quantity and `on` are judged as on an order line; a bad value is a field error, not `Outcome::Refused`. `on` absent means today where the company is |
| `create_price_agreement` | `supply-chain.purchasing.configuration.manage` | Adds an agreement for an active supplier. Optional `max_quantity` is an exclusive ceiling (blank means none; it must be above the minimum quantity). The price applies below `max_quantity`. An active overlap of supplier, item, currency, minimum quantity and dates is refused; agreements with different minimum quantities are tiers, capped or not, and the highest minimum that applies wins. An inactive agreement does not block that break |
| `update_price_agreement` | `supply-chain.purchasing.configuration.manage` | Changes the given minimum quantity, maximum quantity (blank removes it), unit price, dates or `active` flag. Supplier, item and currency stay. A missing agreement is an invalid `price_agreement_id`. The same overlap rule as create |
| `list_returns` | `supply-chain.purchasing.view` | Returns with their lines, newest number first. `ReturnQuery` takes a status, an `order_id` and a `limit` (clamped to 1 to 500; the default query uses 100) |
| `browse_orders` | `supply-chain.purchasing.view` | One page of orders plus the count of every match. Optional `overdue_before` keeps only non-opening `sent` or `partially_received` orders with an outstanding line due strictly before that date. `ListBrowse` carries search (number, reference, opening reference, supplier name or code), a column id, direction, offset (0 to 100,000,000) and limit (1 to 100). A limit or offset outside those bounds is `Error::Invalid`. `list_orders` stays capped |
| `order_deliveries` | `supply-chain.purchasing.view` | Same paged order read as `browse_orders`, returning `OrderDelivery` summaries (`next_due`, `distinct_dates`, `missing_dates`, `overdue_lines`) under `DeliveryFilter`; see [Delivery dates](#delivery-dates) |
| `receivable_orders` | `supply-chain.purchasing.view` or `orders.receive` | Non-opening sent and partially received orders for the receive form, newest first across companies. Takes `ListBrowse` and returns one page (1 to 100) and the match count. Search matches number, reference, supplier name or code across every such order |
| `browse_price_agreements` | `supply-chain.purchasing.view` | One page of agreements plus the count. Search matches supplier name, supplier code or item reference. `list_price_agreements` stays capped |
| `browse_requests` | `supply-chain.purchasing.requests.view` | One page of requests with lines plus the count. Search matches number, title, category or a line description. `list_requests` stays capped |
| `browse_returns` | `supply-chain.purchasing.view` | One page of returns with lines plus the count. Search matches return number, order number or reason. `list_returns` stays capped |
| `browse_delivery_notices` | `supply-chain.purchasing.view` | One page of notices for one company plus the count. Search matches notice number, order number, supplier, reference or forwarder. |
| `get_delivery_notice` | `supply-chain.purchasing.view` | One notice with lines, history and freight bills, or `None` |
| `delivery_notice_in_tenant` | `supply-chain.purchasing.view` or `.orders.receive` | The same notice by its id alone, for its own page. With `orders.receive` alone: no draft and no freight bills |
| `notice_for_receipt`, `notice_for_receipt_on` | `supply-chain.purchasing.view` or `.orders.receive` | A notice as a receipt reads it: order, status, delivery order number and, per current order line, the announced and arrived quantities. See [Goods received against a notice](#goods-received-against-a-notice) |
| `record_notice_receipt_in`, `reverse_notice_receipt_in` | `supply-chain.purchasing.orders.receive` | Add a posted receipt's accepted quantities to the notice it names, or take them back, on the caller's mutation transaction |
| `open_notice_document` | `supply-chain.purchasing.view` | Opens one delivery document PDF stream on a company's notice for reading, or `Error::NotFound` |
| `supplier_ids_matching` | `supply-chain.purchasing.view` | Supplier ids whose name or code matches the search. A blank search matches nothing |
| `supplier_names` | `supply-chain.purchasing.view` | Names for supplier ids the caller already holds. Missing ids are absent |
| `get_return` | `supply-chain.purchasing.view` | One return with its lines, or `None` |
| `create_return` | `supply-chain.purchasing.orders.manage` | A draft against current lines of a partially received or closed order. Reason required |
| `update_return` | `supply-chain.purchasing.orders.manage` | Replaces a draft's reason and lines |
| `submit_return` | `supply-chain.purchasing.orders.manage` | Completes a draft or unlinked submitted return. See [return handling](#purchase-returns) |
| `cancel_return` | `supply-chain.purchasing.orders.manage` | Cancels a draft or a submitted return outside Workflow approval |

A write answers `Outcome::Saved(record)`, `Outcome::Refused(refusal)` or
`Outcome::CompanyArchived`. `Refusal` is every reason short of
authorization a page names: `Invalid` (one `FieldError` per field, with a
1-based `line` for line errors and form labels in `Refusal::text()`), `SupplierNotFound`, `AlreadySet`, `SupplierInactive`,
`SupplierEmail`, `MailUnavailable`, `EmailPending`, `EmailTotals`,
`TaxCodeNotFound`, `RequestNotFound`, `OrderNotFound`, `GoodsReceived`,
`InvalidTransition { status, target }`, `NoLines`,
`RuleChanged`, `ApprovalRuleRequired`, `OpeningReferenceUsed`, `OpeningOrder`, `ReturnNotFound`, `DeliveryNotFound`, `StaleDraft`, `NoticeGoodsReceived`, `DeliveryDocumentQuarantined`, `FreightBillNotFound`, `ForwarderNotFound`, `ForwarderInactive`, `ManagedByWorkflow`, `SubmitRefused` and `NeedsSupplyChain`. `Refusal::text()` is Bilimbi's reader-facing sentence for
each (`Web.Refusals.text/1`), so the pages do not drift apart in wording. A
missing grant is `Error::Forbidden`; a company the scope cannot see is
`Error::NotFound`.

## Upgrade and assignment

Staff loses all 19 Supply Chain permissions when built-in roles reconcile.
No account receives a replacement automatically. Keep Staff for ordinary work
and assign each job in Authz for the companies where the person works.
Assign a desk in each permitted company. A desk alone grants no job. Give reviewers and submitters access to Workflow
(`workflow.approvals.view`, currently included in Staff) and a linked Person.

A Tenant Admin can rename these accounts and send their password email for Purchase requester, Buyer, Supply chain and Warehouse. Purchasing approver, Tenant Owner and the portal roles stay with the Owner.

| Assign | To people who | Limits |
| --- | --- | --- |
| Purchase requester (`purchase_requester`) | Prepare, submit and cancel their requests | The request form accepts estimates. No orders, supplier list or agreement prices. |
| Supply chain (`supply_chain`, a Platform role this Domain extends) | Everything Buyer does, and add, link and edit vendor companies, their contacts and files in the shared company records, which adding a supplier or forwarder needs | No approval, receipt posting, tax, price or forwarder setup (adding a forwarder also needs `configuration.manage`). |
| Buyer (`purchasing_buyer`) | Maintain suppliers, convert approved requests to orders, send and follow up orders and prepare returns | Cannot add a supplier or forwarder company. No approval, receipt posting, tax or price setup. |
| Purchasing approver (`purchasing_approver`) | Decide requests, orders and returns in Workflow and cancel previously approved orders with a reason | No drafting, sending, receipt posting or rule changes. |
| Warehouse (`warehouse`) | Receive and reverse goods, transfer, pick and pack | No general Purchasing view, landed costs, opening balances or setup. |

1. Before upgrading, list the holders of Staff, their companies, open orders,
   requests, returns and pending reviewers. Review custom roles, direct overrides,
   group assignments and agent permissions separately. They can still grant access.
2. Publish Workflow rules for requests, orders and returns in each buying company
   through Tenant Admin or Tenant Owner. Make sure another eligible person can
   decide each stage. **Every direct confirmation described below requires
   `supply-chain.purchasing.direct.approve`** when no rule is published. This
   includes line amendments and posting returns. Only Tenant Owner receives the
   exception by default. Without it, a buyer can ask someone with that right to confirm a draft order.
3. Run the normal upgrade and built-in role reconciliation (`seed-production`).
   Check reported code and name collisions. Assign jobs to the people identified
   above and verify each desk before resuming work. Reconciliation preserves
   records and existing assignments. It adds the buying grants to the Platform's
   Supply chain role and changes no assignment: every Buyer keeps working, but
   adding a supplier or forwarder company also needs Supply chain's vendor rights.
   Assign Supply chain to the buyers who add suppliers (they can then drop Buyer);
   people who add forwarders still need `configuration.manage` alongside Supply chain.
   Test a pending approval and a partial receipt.
4. Update custom roles as needed. Grant `requests.view` for request pages and
   operations, `suppliers.manage` for supplier writes and `orders.cancel` for
   cancellation alongside the applicable decision or management right. Give
   `configuration.manage` separately for tax, agreements and forwarders.
   See [Receiving](../receiving/README.md) for the separate landed cost grants.

Built-in grants cannot specify Mine. Request reads and changes use the Authz
Mine predicate on the creator unless the person also holds purchasing `view`
in that company. General search and reports still require purchasing `view`.
Combining jobs can therefore widen visibility. Keep approval and receipt work
separate from preparation. The approved order history determines cancellation
authority even after an amendment.

Supply chain holds the Buyer grants from Purchasing plus Core's vendor rights
(not `configuration.manage`), so it replaces Buyer for people who add suppliers;
people who add forwarders also need `configuration.manage`. Buyer stays
for two reasons. Nobody who holds it loses anything, and the Platform
reconciles roles but never deletes one, so removing it would leave its holders
on a role no release maintains. It also remains the job for people who work
orders against the existing supplier list without adding vendor companies, and
the only one of the two that can be limited to one company: Supply chain is
granted tenant-wide, so its holder works wherever they have a desk.
Nobody is moved automatically. To move a buyer who adds suppliers, assign
Supply chain (the Platform grants it tenant-wide, never for one company; a desk
still decides where the person works), check the person can add a supplier,
then remove Buyer. Do not give broad company administration just to edit a supplier.

Run `BILIBI_ENV=development cargo run -p bilibi-supply-chain-walkthrough --bin job-roles`
with the [walkthrough environment](../README.md#walkthrough) on an empty
disposable database. It exercises Staff, the company-limited jobs (a Buyer
refused on creating or linking a new supplier company with the Supply chain
role named while still able to attach an unlinked supplier to an existing Core
vendor, then Supply chain adding the supplier), a
second desk, approval, cancellation, receipt posting, transfers, picking,
packing, and Tenant Admin account updates on the ordinary jobs (refused on
Purchasing approver).

## Authorization and company scope

Every call authorizes its capability for the scope's signed-in actor and the
target company when it runs, through Core Company's
`bilibi_company::authorize_work_target` (Bilimbi `authorize_company_target/3`): an operating company of the tenant where the person has desk access and the role holds the capability. A desk is not a grant, and a trading partner is refused. Writes then take `bilibi_company::require_writable` with the row lock
inside their mutation transaction, so an archived company is refused and one
company's purchasing writes run one at a time; that lock is also what makes
a code unique without a race and, later, keeps a supplier from being
deactivated while an order names it and the gapless numbering safe. Every
write records its actor and any impersonator from the scope through
`MutationBoundary`; no function takes an actor or actor ID. The Tenant Owner
role holds every staff capability; the portal-audience ones belong to the
portal roles described under [Delivery portal](#delivery-portal):

| Capability | Verb |
| --- | --- |
| `supply-chain.purchasing.view` | view |
| `supply-chain.purchasing.requests.view` | view |
| `supply-chain.purchasing.suppliers.manage` | manage |
| `supply-chain.purchasing.orders.cancel` | cancel |
| `supply-chain.purchasing.direct.approve` | approve |
| `supply-chain.purchasing.followup.manage` | manage |
| `supply-chain.purchasing.configuration.manage` | manage |
| `supply-chain.purchasing.approval.manage` | manage |
| `supply-chain.purchasing.requests.manage` | manage |
| `supply-chain.purchasing.requests.approve` | approve |
| `supply-chain.purchasing.orders.manage` | manage |
| `supply-chain.purchasing.orders.approve` | approve |
| `supply-chain.purchasing.orders.receive` | receive |
| `supply-chain.purchasing.opening-orders.record` | record |

The Authz domain is `supply-chain` (a capability segment may not carry an
underscore). Staff receives no Supply Chain grants. See [Upgrade and assignment](#upgrade-and-assignment).

Workflow checks `supply-chain.purchasing.approval.manage` in the target company
to read published rules or to publish or withdraw rules for purchase requests,
orders and returns. The write check applies from the Workflow page and through
AI Connect. Only Tenant Owner and Tenant Admin receive this grant by default.
Purchasing also grants Tenant Admin `workflow.approvals.view` to open the
Workflow page directly.
The purchase request, order and return lists show **Approval rules** when the
reader holds both `supply-chain.purchasing.approval.manage` and
`workflow.approvals.view` at the current desk.
The button opens the matching case at `/workflow/approval-rules`
and passes the company filter when a company is selected. Approval exception
reviews require `supply-chain.purchasing.configuration.manage`.

## Suppliers and tax codes

A supplier is a party the company buys from: a `code` unique in the company
and fixed for good (at most 50 characters), a `name` (at most 200), and
optional contact and address facts (`contact_name`, `email`, `phone`,
`address_line1` to `address_line3`, `locality`, `postcode`, `country_iso`,
`admin1_code`). `country_iso` is stored upper-cased and must be two letters.
`code` is letters, digits, `.`, `_` or `-`, and starts with a letter or digit.
`email`, when set, has one `@`, no whitespace, a dot in the domain and a
letter-only final label. A supplier is deactivated, never deleted.

Creating a supplier creates the Core company in the same mutation (the
supplier code is the company code), assigns the vendor relationship from the
working company to that organisation, stores `party_kind` and `party_id`, and
records `supply_chain/purchasing.supplier_registered` (version 1). The list
also includes current vendor-relationship targets that have no purchasing row
yet. A `finance/payables.vendor_registered` event inserts the purchasing row
when one is missing. Creating a supplier needs
`supply-chain.purchasing.suppliers.manage`, and creating a forwarder needs
`supply-chain.purchasing.configuration.manage`; both also need Core's
`admin.company.create` and `admin.company.vendor.manage` (Edit vendors).
Linking a new supplier row to an existing Core company
(`create_supplier_for_party`) needs `supply-chain.purchasing.suppliers.manage`
and only `admin.company.vendor.manage`. The built-in Supply chain role holds
both Core rights. The Add supplier and Add forwarder dialogs check them on
opening, and the writes check them again, refusing with "Ask your administrator
for the Supply chain role to add a supplier." (`Refusal::NeedsSupplyChain`).

When the vendor already exists in Core, `create_supplier_for_party` links it
instead: `party_id` is proven through Core as a live, available company
(even when a vendor relationship already exists), the vendor relationship
and registration event are recorded, and no Core company is created. A
supplier row is per buying company, bound by
`(company_id, party_kind, party_id)`, so the same vendor in two buying
companies is two rows (each with its own code) and one portal party.
Calling it again for a linked party returns the stored supplier unchanged,
before it checks the input; a missing, non-positive, archived or unavailable
`party_id`, or a code already used by another supplier of the buying
company, is refused as usual. It needs `admin.company.vendor.manage` as well as
`supply-chain.purchasing.suppliers.manage`.

`update_supplier` edits a linked supplier the same way as any other: only the
fields in `SupplierChanges` change (`name`, contact facts, address, `active`),
so a field a person changed stays until a later call names it. Its code never
changes, and neither does a Core party once set.

A supplier recorded before Core links has no party. Link it with **Link vendor**
on the Suppliers page, or with `supply_chain.purchasing.supplier.update`
(`company_id`, `supplier_id`, `party_kind`, `party_id`). The party must be a
current vendor of the buying company; add it as a vendor in Core first. Because
the company is already a Core vendor and this changes nothing in Core, it needs
only `supply-chain.purchasing.suppliers.manage`. If
another supplier already holds it, the same write takes the party from that
duplicate and deactivates it, provided nothing names the duplicate: no order,
order charge, price agreement or Receiving landed cost. Otherwise the link is
refused. A module contributes its own check under
`supply_chain/purchasing.supplier_record_checks`. Finance bills are not read
here; they belong to the Core vendor, and ones that name an order need a
supplier with that order. The supplier keeps its ID and orders. The same write records
`supply_chain/purchasing.supplier_registered` for the supplier and for each of
its open orders (submitted, approved, sent or partially received).

Order line validation reads only the active tax codes its lines name, not the
company's whole tax code table. A tax code is a company's configuration: a `code` (at most 20 characters),
a `name` (at most 120) and a `rate` in percent from 0 to 100 with up to
four decimal places, refused rather than rounded when finer. An order line
that names a tax code snapshots its rate, so changing a rate affects future
lines only. The code ships no supplier, tax code, unit or currency: all are a
company's data. `update_supplier` and `update_tax_code` change only the
fields given, by the same rules; a blank optional text clears it. An
inactive supplier or tax code takes no new orders, and its history stays.

A page's Activate or Deactivate button, or on/off switch, sends the state it
names and, as `expected_active`, the state it showed. This covers suppliers
and tax codes on Suppliers, forwarders on Delivery notices and price
agreements. When the record has already left that state, the write is refused
and nothing changes: "Supplier ACME is already inactive.", "Tax code SST is
already active.", "Forwarder FAST is already inactive." or "This price
agreement is already off." A page opened before someone else deactivated a
supplier therefore cannot reactivate it. `expected_active` is optional on
`supply_chain.purchasing.supplier.update`, `tax_code.update` and
`price_agreement.save`, and in `SupplierChanges`, `TaxCodeChanges`,
`ForwarderChanges` and `PriceAgreementChanges`; a caller that omits it may
still ask for the state a record already has.

### Supplier status events v1

Each time a supplier's `active` flag changes, the same mutation records
`supply_chain/purchasing.supplier_deactivated` or
`supply_chain/purchasing.supplier_reactivated` (version 1), so the event
commits or rolls back with the change. Every writer does: the Suppliers page,
`update_supplier`, `supply_chain.purchasing.supplier.update`, and the link
that takes a vendor from a duplicate and deactivates it. A save that leaves
`active` as it was, a preview and a refused write record no status event,
except that linking an inactive supplier records `supplier_deactivated`.

The subject is `supplier:<supplier_id>`, shared with the supplier's own
`supplier_registered` event, so the three arrive in recording order.
Deduplicate deliveries by tenant, publisher and key. Each transition has a key
of its own (`<event name>:<company_id>:<supplier_id>:<n>`), so deactivating,
reactivating and deactivating again is three events. The payload has the
fields of `supplier_registered`, read after the change:

```json
{
  "company_id": 7, "supplier_id": 42,
  "party_kind": "company", "party_id": 311,
  "code": "ACME", "name": "Acme Supplies"
}
```

`party_kind` and `party_id` are null for a supplier with no Core party. That
includes the duplicate that has just given up its vendor: its deactivation
names the supplier row only, because the party now belongs to the supplier
that took it, which stays as it was. Match a status event to your own record
by `supplier_id` (with `company_id`), not by party: one Core party may be a
supplier of several buying companies, each active or not on its own.

`supplier_registered` does not carry `active`. On subject
`supplier:<supplier_id>`, treat each registration as active until a later
status event says otherwise: a supplier created or linked inactive records its
registration and then `supplier_deactivated` in the same mutation. A link that
reactivates records `supplier_reactivated` after the registration. The copies
of `supplier_registered` on subject `order:<id>` say nothing about `active`.
A supplier row inserted from `finance/payables.vendor_registered` is active
and records no event until it is deactivated. Suppliers deactivated before
this contract have no event; read `active` from the facade or
`supply_chain.purchasing.supplier.list` to learn their state once.

## Purchase requests

A request is a numbered ask to buy: a `title` (at most 200 characters), an
optional `justification` (1000), `needed_on` date (`YYYY-MM-DD`),
`currency_code` (three letters, checked via `core/currency`) and `category`
(at most 100 characters), and lines, each a `description` (500), an optional
`external_item_ref` (100), a `quantity` above zero with up to four decimal
places, a `unit` (20), and an optional non-negative `estimated_unit_price`
under 10^16 with up to four decimal places (line total under 10^20).
The database numbers each company's requests 1, 2, 3, ... without gaps.
Optional `custom_fields` is a patch for record type `purchase_request`.
An empty patch stores nothing on create and keeps the stored object on
update. A null value clears one key. Unknown keys are refused. Definitions
stay in `base/custom_fields`.

| From | To | Function | Who |
| --- | --- | --- | --- |
| (new) | draft | `create_request` | requests.manage |
| draft | draft | `update_request` | requests.manage |
| draft | approved or submitted | `submit_request` (at least one line) | requests.manage (approved directly when no rule is published; submitted to Workflow when a rule is published) |
| submitted | approved or rejected | Workflow decision (`supply_chain.purchasing.request.approval.decide`) | requests.approve, excluding preparers per Workflow policy |
| submitted | draft | Workflow recall (`supply_chain.purchasing.request.approval.recall`) | requests.manage or requests.approve (increments `version`) |
| draft, submitted, approved | cancelled | `cancel_request` (reason) | requests.manage (refused while submitted in Workflow approval) |

Every creation and transition appends a history row (`RequestEvent`) with
the actor, any impersonator, the reason and the time the database recorded
it, in the same mutation as the change. With no published rule, `submit_request`
confirms the draft directly to `approved`, recording who confirmed it in
`submitted_by_user_id` and leaving `decided_by_user_id` absent. Only a draft
changes; a request in another status is refused as `InvalidTransition`.

## Delivery dates

**Next due** shows the earliest known date on a current line with quantity still to receive. Each line uses the supplier’s `confirmed_on`, then `requested_on`, then the order’s `expected_on` default. Expand the date for the lines in due order with their remaining quantities and units. Undated lines sort last. When outstanding lines have no date, **Next due** shows **Unknown** on both the list and the order detail page. A receipt, reversal or return changes which lines are outstanding through the recorded received quantity. Opening, closed and cancelled orders have no deliveries to chase and show `—`.

**Overdue** includes sent and partially received orders with at least one outstanding line due before today in the buying company. A line due today is on time. `Purchasing::order_deliveries` returns each order and its `next_due`, `distinct_dates`, `missing_dates` and `overdue_lines` under the same view grant as `browse_orders`. Use `DeliveryFilter::All`, `Overdue` or `Before(date)`. Both reads and the `supply_chain.purchasing.order.list` operation sort and filter before paging. The operation accepts `search`, `sort` (including `next_due`), `descending`, `overdue`, `offset` and `limit` (1–100) alongside company and status. Its `total` counts all matching orders.

### Upgrade notes for agents

Run the usual migration. `supply-chain-purchasing-020-order-line-dates` adds nullable dates without changing existing orders. In exhaustive Rust literals for `NewOrderLine` and `OrderLine`, add `requested_on: None, confirmed_on: None`. Callers using `..NewOrderLine::default()` need no change. The enclosing draft, request conversion, opening, update and amendment constructors keep their shape.

Supply ISO dates (`YYYY-MM-DD`) on individual lines. A missing date on create stays empty. On draft replacement or amendment, omit a date to keep it for the same goods and unit at the same line number. Send a blank string to clear it. Date changes alone keep the order’s approval and sending status. Superseded lines keep their own dates. The create and amend operations accept both fields. The create-from-request operation also accepts `expected_on` and copies the approved request lines. In the draft editor’s spreadsheet paste, requested and confirmed dates follow the tax code.

## Purchase orders

An order buys from one active supplier of the company in one currency (a
`currency_code` of three letters, stored upper-cased; the company's
currencies are its data, never a list here), with an optional `reference`
(100), `notes` (1000) and `expected_on` date. Each line is a `description`
(500), an optional `external_item_ref` (100), a `quantity` above zero, a
`unit` (20), a `unit_price` from zero, and an optional `unit_weight` from zero,
each under 10^16 with up to four decimal places, optionally a `tax_code_id`
naming an active tax code, whose rate the line snapshots, and optional ISO
delivery dates (`requested_on`, `confirmed_on`; see
[Delivery dates](#delivery-dates)). Draft orders also
accept optional expected `charges` (`NewOrderCharge`). A blank `unit_price` on create, update or
amendment is filled from the active agreement for that supplier, item
reference, currency and date whose minimum quantity is the greatest one at
or below the line quantity and whose maximum quantity, when set, is above
it, then the latest effective date. Lookup
trims the currency, requires three letters and compares it upper-case, and
trims the item reference, so `myr` matches a stored `MYR` and a padded item
reference matches the stored one. A typed
price, including zero, is kept and records no agreement. No match is
refused as a blank price. Optional `custom_fields` is a patch for record type
`purchase_order`, with the same empty-patch, null-clears-one-key and
unknown-key rules as a request. An order made from a request starts with
an empty object; the request's values are not copied. A line's total (quantity times unit price)
must stay under 10^20 ("makes the line total too large"), so an order's
totals always fit the decimal type they are computed in. The database
numbers each company's orders 1, 2, 3, ... without gaps, and records the
request an order was made from. A request may be ordered more than once.
Readers with access to orders see links to each order and its status on the
request. The action becomes **Create another order** after the first draft.

When copying lines, the request's needed date becomes each requested date
and the order's expected delivery unless the buyer supplies an expected date.
The usual supplier, item, quantity, currency and expected-date lookup sets
the price and agreement ID. Without a match the draft uses the estimate,
or zero if missing or in a different currency. Explicit replacement lines
keep the usual manual pricing rules. Requests carry no tax code or supplier
promise. Use **Edit draft** to set tax, confirmed dates and the optional
**Deliver to** address (up to 500 characters) before confirmation.

With no published rule, **Send for approval** on a draft notifies staff
who can see, manage and directly confirm orders in that company. The order
remains a draft. Editing it clears the request for confirmation. Repeat
clicks on an unchanged draft send no further notices. The recipient reviews
the current order and chooses **Confirm order**. The raw `submit_order`
facade still requires direct approval authority when no rule exists.

| From | To | Function | Who |
| --- | --- | --- | --- |
| (new) | draft | `create_order`, `create_order_from_request` (an approved request) | orders.manage |
| draft | draft | `update_order` | orders.manage |
| draft | approved or submitted | `submit_order` (a line, an active supplier; direct to approved when no rule is published, or submitted to Workflow under a published rule) | orders.manage |
| submitted | approved | Workflow `supply_chain.purchasing.order.approval.decide` | view and orders.approve, independent of preparer |
| submitted | draft or submitted | Workflow reject or `supply_chain.purchasing.order.approval.recall` (initial orders return to draft; amended orders release the pending round for amendment, resubmission or cancellation) | view and orders.approve, or orders.manage |
| approved | sent | `send_order`, or [emailing the order](#email-an-approved-order) | orders.manage |
| approved, sent, returned submitted | same, approved or submitted | `amend_order` (reason) | orders.manage |
| sent | partially received or closed | `record_receipt` | orders.receive |
| partially received | closed | `record_receipt`, `close_order` (reason) | orders.receive, orders.manage |
| partially received, closed | partially received if short, otherwise stays closed | `reverse_receipt` (reason) | orders.receive |
| closed | partially received if short, otherwise stays closed | [Posting a purchase return](#purchase-returns) | See return handling |
| draft, unlinked/returned submitted, approved, sent, partially received | cancelled | `cancel_order` (reason; nothing received; refused while waiting in Workflow) | orders.cancel and either orders.approve after reviewer approval or orders.manage otherwise |

- **History and optional approval.** Every creation and transition appends an `OrderEvent` (actor,
  any impersonator, reason, database time) in the same mutation as the
  change. With no published purchase-order approval rule (`supply_chain.purchase_order`), `submit_order` confirms the order directly to `approved`, recording the buyer in `submitted_by_user_id` and leaving `approved_by_user_id` absent. With a published rule, `submit_order` opens a Workflow round (`approval_request_id`, `approval_pending = true`), and Workflow enforces preparer independence before setting `approved_by_user_id`. Migration `016-order-workflow-approval` installs an equivalent one-stage independent rule for every company that already submitted, approved or amended a non-opening order, including one later returned to draft or cancelled before approval.
- **Amendments.** An amendment of an approved, sent or returned amended order is numbered per
  order and kept for good. Its lines replace the current ones, which stay
  on the order marked with the amendment that superseded them. A change to
  any line (description, item reference, quantity, unit, price, weight or tax) or to
  the number of lines clears any sending date and confirms the new revision directly when the company has no published approval rule, or submits a fresh Workflow round when a rule is published; a change to delivery dates, `reference` or `notes` alone on an approved or sent order
  keeps the status. A partially received order is closed short instead.
- **Receipts.** Receiving's seam. `record_receipt` takes `ReceiptLine`s
  (`line_id`, `quantity` above zero), each naming a current line once, and
  the `tolerance_percent` (0 to 100, four places) the caller's company
  configured: a line's received quantity stays at or below its ordered
  quantity raised by that percentage ("exceeds the ordered quantity", or
  "... and the tolerance"). A sent order becomes partially received; one
  whose current lines are all received in full closes ("every line
  received in full"). `reverse_receipt` subtracts, never below zero
  ("exceeds what was received"), and reopens a closed order only if a
  current line is short. A reduction of excess alone keeps the original
  closing date and status history. The goods receipt itself is
  Receiving's record.
- **Totals.** A line's `line_total` is quantity times unit price, rounded to
  the currency's decimals (Core Currency's `minor_units`, half away from
  zero). Its `tax_amount` is that rounded total times the rate over 100,
  rounded the same way. An order's `subtotal`, `tax_total` and `total` add the
  rounded figures of its current lines. `purchasing/src/money.rs` is the only
  place this is worked out: pages, previews, the order-line port, order events,
  the portal, agent reads and the purchase return page use its result.
  - A new or draft order rounds its lines, tax and totals at its currency's
    own decimals (JPY 0, KWD 3).
  - An order that had already left draft when this rule arrived keeps the
    figures shown then: lines and totals at two decimals, with the totals
    saved by migration 010, which may differ from the sum of the rounded
    lines. They last until the order goes back to draft or is submitted again,
    as an amendment that changes its lines does.
- **Amounts people type.** Expected charges and freight bills are refused,
  never rounded, when they have more decimals than their currency.

### Email an approved order

Choose **Email supplier** and check the address and total before **Send email**.
The dialog also says where the supplier's replies go: to the work email of the
person sending the order, or of the order's creator when the sender has none and
the creator still has a desk and Purchasing order access at the order's company.
Otherwise, replies go to the installation's no-reply sender and the dialog says so.
If the address is missing, someone with permission to manage suppliers
(`supply-chain.purchasing.suppliers.manage`) can save it on the order.
**Mark as sent** records an order sent outside Bilibi.

In AI Connect, preview `supply_chain.purchasing.order.email` with `company_id`,
`order_id` and `expected_revision` from `order.get`. Review `to`, `reply_to`
(`null` when replies go to the no-reply sender), `reply_to_name` (`null` when
no display name is set), `subject` and `body`. After approval, commit the
unchanged operation. A change to the recipient, reply address or message
requires a fresh review. The recipient comes from the buying company's
supplier. To correct it, use `supply_chain.purchasing.supplier.update` with
`email` and `expected_email` (the saved address, or an empty string for a
missing address) and no other change.

**Print** and the email use the same order details. These include the
supplier reference, delivery address, expected delivery, item codes, line
descriptions, requested and confirmed dates, quantities, prices, tax and
totals. The buyer chooses the address on the draft. No address is inferred.
Closing or cancelling an order does not email the supplier.
Internal notes, custom fields and freight estimates stay out. Its wording is
packaged, so the email sent is the one reviewed. When an order still has the
total saved by migration 010 and its lines add up to a different figure, a
**Rounding** line shows the difference and the approved total stays.

The order stays approved while Base Queue waits to deliver the email, and
another email or **Mark as sent** is refused until it finishes. Check
**Email** on the order or `email_status` in `order.get`. Base Mail acceptance
moves the order to sent and records the transition in History. This does not
prove receipt.

- **Before it leaves**: Queue takes the company lock and checks the
  permissions, approved order, supplier and reply-to details, and rendered
  message again. A changed address, reply-to or order cancels the email and
  needs a new review.
- **While it leaves**: amending or cancelling the order, and changing the
  supplier's email or active state, are refused until the email is answered.
  This normally takes a few seconds.
- **If the outcome is uncertain**: no retry sends another copy. The order says
  an email was already tried, and a later email that fails does not hide that.
  Check with the supplier, then email it again or use **Mark as sent**.

Migration `supply-chain-purchasing-019-order-emails` adds an attempt record without changing existing orders.

### Purchase returns

`submit_return` posts a draft or unlinked submitted return in one step when the
company has no published `supply_chain.purchase_return` rule. With a published
rule, it sends the return to `base/workflow`. Final approval posts it in the
same transaction as the decision. The decision requires `orders.approve` and
an independent reviewer. Workflow excludes the creator, submitter, and prior
draft or submission actors, including recorded impersonators. The return case
disables delegation and uses the return total for display only.

Draft saves, submission previews and submission count other drafts and
submitted returns against current receipts on each line. Final approval counts
only other submitted returns, so a pending return takes priority over drafts
after a receipt correction. If too little remains at final approval, the
decision is refused with the order line and the available and requested
quantities. The return stays pending, and reviewers can still reject it or
buyers can recall it.

Posting subtracts the quantities and reopens a closed order only if a current
line is short. It publishes an updated `order_status_changed` snapshot even if the order
status stays the same. It also records [one event per returned line](#goods-returned-v1).
A posted return is final.

Rejection cancels the return, records the decision reason in its history, and
releases the reservation. Recall requires `orders.manage` and returns it to
draft, where its quantities still count as reserved. Withdrawing a rule leaves
pending approvals in Workflow. Migration
`supply-chain-purchasing-018-return-workflow-approval` adds version and approval
fields while preserving existing return history. It publishes no rule. A
submitted return without a Workflow link keeps its original submitter when
completed under the company's current rule.

## Who is told about an approval

Outcome notifications from Purchasing are recorded in the same transaction as
the change, whether it comes from a page, AI Connect or a facade call.

| What happens | Who gets a notification |
| --- | --- |
| A buyer asks someone else to confirm a draft without a published rule | Staff able to confirm that order |
| A purchase request, purchase order or purchase return completes with no published rule | Nobody |
| A record is sent for approval | Workflow lists it under **Approvals** and notifies the approvers |
| Someone else returns a purchase request or purchase order to draft, rejects it, or cancels it while submitted | The person who submitted it, with the reason |

Purchasing outcome notifications open the request or order. Workflow owns
notifications for purchase return approvals. An opening order tells nobody.
Purchase requests, purchase orders and purchase returns register no separate Purchasing
bell list; Workflow **Approvals** is the single inbox whenever a company
publishes an approval rule. The approval summary for a purchase request or a
purchase order leads with who it is for: the supplier, or the person who
requested it. Each line is labeled Line 1, Line 2, and so on. The text names
the item and its reference, the quantity, the unit, the unit price and, when
the reader holds `supply-chain.purchasing.view`, the last unit price with its
unit, above the amount.

## Orders already partly billed

For an order still open when the company starts here, a loader calls
`create_order` with the original quantity and `NewOrderLine.already_billed_quantity`
on each line. Use the line's unit and a non-negative decimal with up to four
decimal places. A blank value means zero. Submit the order and then send it,
then record the [opening receipts](../receiving/README.md#opening-receipts).
With no published purchase-order approval rule, submit confirms the order and
tells nobody. With a published rule, Workflow lists it under Approvals until
someone else approves it, and only then can it be sent.
No page or AI operation sets the billed quantity.

The amount stays fixed as receipts, reversals and returns change the received
quantity. When replacing draft lines or amending the order, leave the field
blank. Keep each previously billed line at its original position with the same
unit and item reference (or description if it has no reference), and keep
the supplier and currency. Purchasing carries the billed quantity to the new
line ID. The order page shows it under the line quantity.
Migration `supply-chain-purchasing-013-already-billed-quantity` gives existing
lines zero because the company has supplied no prior billing quantity for them.

## Opening orders

A company that moves from another system may need the goods receipts of orders that are already finished there. A receipt needs an order, so record the order first with `record_opening_order`. Then record its receipts as [opening receipts](../receiving/README.md#opening-receipts).

- **One step, one person.** The call records the order and takes it to sent. It was approved in the previous system, so no second person approves it here. History names who recorded it.
- **For loaders in code.** No page and no AI operation records an opening order, because an AI connection does only what a person can do on screen. A loader calls `record_opening_order`, or `record_opening_order_in` to save its own record in the same transaction. Let people start the loader from a page under the same permission.
- **Own capability.** The write needs `supply-chain.purchasing.opening-orders.record`. Tenant Owner holds it; the Staff role does not.
- **No order events.** Finance Payables never learns of the order, so it cannot count the goods as received and not billed. A bill that names an opening order line is held as an unknown line, not matched and paid again.
- **No everyday work.** An opening order is not amended and takes no normal goods receipt or purchase return. The receive form, the overdue filter, delivery notices and the supplier portal leave it out. Close and cancel work as on any order.
- **Safe to rerun.** `opening_reference` names the order in the previous system (at most 100 characters, unique in the company). The same reference with the same facts returns the first order with `already_recorded: true`, even after it closed. The same reference with other facts is refused.
- **Prices.** Every line states its unit price; a blank one is refused, never filled from a price agreement.
- **Date.** An order holds no order date, and this Domain keeps no date on which the company started here, so no date is checked.
- **Labels.** The order list, the header of the order page and History show "Opening order". The page also shows the reference. The list shows it when the order has no other reference, and the search finds it.

Migration `supply-chain-purchasing-012-opening-orders` adds `opening` and `opening_reference` to orders. Existing orders keep `opening = false`. PostgreSQL keeps both values fixed and the reference unique in the company.

## Delivery portal

Suppliers and freight forwarders sign in to the tenant's customer portal
(`core/portal`, ADR 16) and see only their own records. The module adds no
second login: a portal customer is a Person invited by Core Portal, affiliated
with the supplier's or forwarder's company.

- **Binding.** A customer is bound by what its sealed `PortalScope` proves,
  never by an id in the request: its affiliation company is matched against
  this tenant's `suppliers` and `forwarders` rows. Exactly one kind must match.
  No company, no row, or a company that is both supplier and forwarder is
  refused (`Error::Forbidden`). Several buying companies may each keep a row
  for the same party; they are one party with several row ids. Every read and
  write reproves live account standing and affiliation before checking
  capabilities or reading records, carries the tenant predicate and the bound
  party ids, and every write repeats the reproof and binding inside its
  mutation transaction after locking the buying company. A row of another
  party is answered as not found, never as a refusal that reveals it exists.
  Notice list and detail reads and freight bill lists use one database snapshot
  for authorization and record details.
- **Capabilities.** `supply-chain.purchasing.portal.supplier.view` and
  `.manage`, and `supply-chain.purchasing.portal.forwarder.view` and
  `.manage`, are portal-audience keys. The `supplier_portal` and
  `forwarder_portal` roles hold them; staff grant a role to a customer account
  on Core Portal's Customer portal page. Staff capabilities never open a
  portal page, and a portal capability never opens a staff page (Authz
  refuses a mixed role or route at boot).
- **Supplier pages** (`/portal/supply-chain/orders`, `.../orders/{id}`,
  `.../notices/{id}`): the supplier's open purchase orders (sent or partially
  received), one order with its lines and open quantities, and its delivery
  notices (advance shipping notices). It creates and edits a draft notice,
  submits or cancels it, and uploads delivery documents (and downloads them at
  `.../notices/{id}/documents/{kind}`). **Submit** needs the **Delivery order
  number** (the notice's `reference`); without it the field says so and nothing
  is submitted. When no delivery note PDF is attached, Submit first asks
  **Submit without the delivery note?**, because that paper can follow until
  every item on the notice has arrived (a part arrival does not close uploads). After submission the page shows, per item, what has
  arrived ("300 of 500 kg") and what is still to come. The order's **On
  notices** column totals what submitted and accepted notices have still to
  deliver. **Open** is ordered quantity minus received
  quantity and those claims, with a minimum of zero. A notice's own **Open**
  quantity excludes its claim. Drafts reserve nothing. The buying company lock
  covers the open-order check and the quantity cap when creating a notice,
  saving its quantities or submitting it. Quantities over the cap are refused
  by field. While an amended order awaits approval or sending, suppliers see
  the quantities from the linked line and cannot edit notice quantities or submit.
- **Amendments with notice claims.** A submitted or accepted notice's claim
  follows a line through amendments while its position, unit and item reference
  stay the same. Lines without an item reference use the description to match.
  An amendment must keep each claimed line in place and its ordered quantity
  at least as high as its total claim.
- **Forwarder pages** (`/portal/supply-chain/freight-bills`): the notices staff
  assigned to the forwarder and its own freight bills. Forwarders see the
  quantities on their assigned shipment. To draft a bill, choose a submitted,
  accepted or received shipment and enter the currency, amount and any reference or notes.
  An undecided bill stays editable, and only a draft can be submitted.
- **Buyer labels.** When the portal party has records for multiple buying
  companies, portal references include the buyer's name. Same-named buyers
  also get a separate numbered label.
- **Submitting edits.** Submit saves the values in the notice or freight bill
  form and submits the draft in one transaction. Save and Submit refuse stale
  forms. Review the latest saved values before retrying.
- **Staff** see the same records on **Delivery notices**
  (`/supply-chain/delivery-notices`): forwarders (add, deactivate) and notices
  searched and paged in SQL (notice number, order, supplier, delivery order
  number or forwarder; 25, 50 or 100 rows; newest number first). Each notice
  number opens the notice at its own address,
  `/supply-chain/delivery-notices/{id}` (`delivery_notice_path(id)`), which a
  notification, a search result or another module's card can link to. That
  page shows the supplier's name, the order, the delivery order number, the
  note, each item with its progress ("300 of 500 kg", and what is still to
  come), the delivery documents, the forwarder assignment, the freight bills
  and Accept/Reject for a submitted notice or bill. A rejection needs a
  reason, and a notice with goods received against it is not rejected. While
  the notice awaits goods and its order still takes a receipt, **Receive**
  opens Receiving's form for the order with this notice named
  (`/supply-chain/receive?order=<id>&notice=<id>`), for a reader who holds
  Receiving's `view` and `receipts.manage`. The page opens with
  `supply-chain.purchasing.view` or with `supply-chain.purchasing.orders.receive`
  alone (the Warehouse job): that reader sees no draft and no freight bill,
  and opens the delivery documents only to check goods against them: while
  the notice is submitted, accepted or received in a company where they hold
  `orders.receive`, never a draft, rejected or cancelled notice (there the
  page says only which papers are attached). `open_notice_document` and Base
  Media apply the same rule; `view` still reads every notice's papers.
  Accepting or rejecting needs `supply-chain.purchasing.orders.approve`;
  assigning a forwarder needs `.orders.manage`; forwarder configuration needs
  `.configuration.manage` (and adding a forwarder also needs Core's
  `admin.company.create` and `admin.company.vendor.manage`, held by the Supply
  chain role). Each decision writes a history row and an audited
  change in the same transaction, and tells the supplier or forwarder account
  that created the record when that account is still active (otherwise the
  decision commits without a notification). A submitted notice tells the
  receiving team of the buying company and the
  [people who may approve](#who-is-told-about-an-approval) an order there, each
  once, with a link to the notice's own address; see [Delivery notice submitted v1](#delivery-notice-submitted-v1).
  A submitted freight bill tells the order approvers of the buying company. The submission still
  commits when nobody can receive a notification.
- **Delivery documents** appear on the supplier notice page and the staff
  notice record. A supplier can upload or replace a delivery note, packing
  list, shipping document and certificate of analysis while the notice is a
  draft. Base Media checks each upload for PDF content. Each slot points to
  one private attachment. Media checks supplier or staff access and file
  safety on every download. Submission saves each selected PDF as submitted
  evidence and refuses a quarantined PDF
  (`Refusal::DeliveryDocumentQuarantined`) until it is replaced. A paper that
  was not ready may follow: while the notice is submitted or accepted, the
  supplier can upload to a slot that is still empty, and that PDF is submitted
  evidence at once. A filled slot is not replaced after submission, and a
  received, rejected or cancelled notice takes no more papers
  (`DeliveryNotice::takes_document(kind)`).
- Migration `supply-chain-purchasing-014-delivery-notice-documents` moves
  existing delivery notes into the delivery-note slot and keeps the same
  Media asset and file bytes.

Call `portal_upload_notice_document` with a `DeliveryDocumentKind` and a
`bilibi_media::Upload` in place of `portal_upload_delivery_note`. Use
`portal_open_notice_document` in place of `portal_delivery_note_url` for
supplier downloads, or `open_notice_document` for staff downloads. To
check a slot, call `DeliveryNotice::has_document(kind)`. Migration 014
replaces the `delivery_note_asset_id` column and field with document slots.

Migration `supply-chain-purchasing-008-delivery-portal` creates
`supply_chain_purchasing_forwarders`, `_delivery_notices`, `_delivery_notice_lines`,
`_delivery_notice_events`, `_freight_bills` and `_freight_bill_events`. Notices,
lines, bills and history are never deleted; a notice's lines are fixed once it
leaves draft, and a decided notice or bill keeps its status. Migration 025 makes
the exceptions for [goods received against a notice](#goods-received-against-a-notice).

Migration `supply-chain-purchasing-015-delivery-notice-line-versions` resolves
historical notice line links to their matching current order lines without
rewriting stored rows.

### Delivery notice submitted v1

When a supplier submits a delivery notice, the same mutation records one
`supply_chain/purchasing.delivery_notice_submitted` event (version 1), so the
event commits or rolls back with the submission. A notice is submitted once
and never returns to draft, so there is exactly one event per notice. Saving a
draft, a refused submission, a decision, a late document and a receipt record
no such event.

The subject is `delivery_notice:<notice_id>` and the key is
`supply_chain/purchasing.delivery_notice_submitted:<company_id>:<notice_id>`.
Deduplicate deliveries by tenant, publisher and key. The payload is:

```json
{
  "company_id": 7,
  "notice_id": 31,
  "notice_number": 12,
  "url": "/supply-chain/delivery-notices/31",
  "order_id": 42,
  "order_number": 118,
  "supplier_id": 9,
  "supplier_party_kind": "company",
  "supplier_party_id": 311,
  "supplier_code": "ACME",
  "supplier_name": "Acme Supplies",
  "delivery_order_number": "DO-4471",
  "expected_on": "2027-01-15",
  "notes": "Two pallets, rear gate",
  "submitted_at": "2027-01-12T03:20:11Z",
  "documents": ["delivery_note", "packing_list"],
  "line_count": 1,
  "lines": [{
    "order_line_id": 101,
    "line_number": 1,
    "item_ref": "Ev-B/02",
    "description": "Hot-rolled coil",
    "unit": "kg",
    "quantity": "500"
  }]
}
```

- IDs and counts are JSON integers. `quantity` is an exact decimal string of
  up to four places; do not depend on trailing zeroes. `expected_on`, `notes`,
  `item_ref` and the supplier party fields are null when unset.
  `delivery_order_number` is always present on a submission.
- `url` is the notice's own staff address in this tenant, a path a card or a
  message can link to. It opens for a reader with Purchasing `view` or
  `orders.receive` in the buying company.
- `documents` names the slots that held a PDF at submission (`delivery_note`,
  `packing_list`, `shipping_document`, `certificate_of_analysis`). A missing
  paper may be added later without a new event; read the notice for the
  current papers.
- `lines` holds the first 40 lines in notice order and `line_count` the number
  the notice has, so the event stays inside Base's payload bounds whatever the
  notice's length. `order_line_id` is the order's current line at submission,
  the id Receiving's `goods_received` events use. A line's `description` is cut
  at 120 characters.
- The event states what was announced. What then arrives is on Receiving's
  [`goods_received` and `receipt_reversed`](../receiving/README.md#durable-event-contract-version-1)
  events.
- Delivery is at least once and ordered per subscriber, tenant, publisher and
  subject. Consumers own their serde types; the JSON contract is the only
  dependency. Base Events refuses a subscriber inside this Domain, so
  Receiving is not a subscriber: the receiving team is told directly.

**Who is told.** The same mutation notifies, through Base Notifications, the
receiving team of the buying company (live staff who hold
`supply-chain.purchasing.orders.receive`, as the Warehouse job does) and the
order approvers who work in that company, each person once, at most 500. The notification says "Delivery
notice N was submitted.", names the supplier, the delivery order number and
the order, and opens the notice. No new role, setting or list of recipients
exists: give someone the Warehouse job, or that capability, to tell them.

The lookup pages every holder and role candidate, then checks each page of live
staff with Platform's batched effective-capability and work-target reads
(`effective_capabilities_in_company_many`, `authorize_work_targets`), keeping
the same per-account tenant, company, capability, account-state and
direct-denial rules, the same ascending order and the 500-person limit.
`fixtures/walkthrough/src/approver_reads.rs` (`BILIBI_ENV=development cargo run
-p bilibi-supply-chain-walkthrough --bin approver-reads` on a fresh disposable
database) checks the refused and eligible accounts, the limit, and a changed
desk or lifted denial across lookups; CI runs it on its own fresh database.

### Goods received against a notice

A goods receipt may name one delivery notice of its order
(`NewReceipt::delivery_notice_id` in Receiving). When that receipt is posted,
Receiving calls `record_notice_receipt_in` on its own mutation transaction,
after `record_receipt_in`: each notice line gains the accepted quantity of the
order line it follows (`DeliveryLine::arrived`). Reversing the receipt calls
`reverse_notice_receipt_in`, which takes the quantity back. Receipt, order,
notice, audit and outbox commit together.

Every receipt posted or reversed against an order (`record_receipt_in`,
`reverse_receipt_in` and their wrappers), whether or not it names a notice,
settles the order's submitted, accepted and received notices. A notice is
`received` when goods arrived on it and nothing is still to come on any line.
Posting a receipt only closes a notice. Only a reversal moves a received
notice that no longer meets the rule back to `accepted` (when staff had
accepted it) or `submitted`. Each change writes a history row.

- A notice takes receipts while it is `submitted` or `accepted`; staff need
  not accept it first. Naming a draft, rejected, cancelled or already received
  notice, or one of another order, is refused. More than was announced may
  arrive on the last receipt; the order's own tolerance still applies.
- What is still to come on a line (`to_come()`) is announced minus arrived,
  never more than the order line can still take. A line that the order has
  removed, received in full or closed has nothing to come, and neither has a
  received, rejected or cancelled notice. Forwarders, and suppliers while the
  order is not sent, see announced minus arrived, not what the order can take.
- A notice's claim on its order line is what it has still to come, so goods
  received against a notice are not counted twice in **Open**. A received
  notice claims nothing.
- A notice on which nothing arrived is never `received`. Closing the order and
  posting a purchase return settle nothing: a notice left open on a closed
  order shows nothing to come.
- The statuses are `draft`, `submitted`, `accepted`, `rejected`, `cancelled`
  and `received`. They stay the notice's own status column with its history
  table, as on orders, requests and returns; Base Workflow is used in this
  module for approvals only.

Migration `supply-chain-purchasing-025-delivery-notice-receipts` adds
`received_quantity` (0 for every existing line) to
`supply_chain_purchasing_delivery_notice_lines`, admits the `received` status,
and lets a submitted line change only that quantity. It also lets an accepted
notice become `received`, and a received one reopen. Existing notices keep
their status.

### Upgrade notes for agents

- A notice is submitted only with a delivery order number. Pass it as
  `DeliveryChanges::reference` (or set it on the draft first); a submission
  without it is `Refusal::Invalid` on field `delivery_order_number`. Notices
  submitted before this rule keep whatever reference they had, including none.
- `DeliveryStatus` has a sixth value, `Received`. A `match` on it needs the
  new arm; treat it as final unless a receipt is reversed. Use
  `DeliveryStatus::awaits_goods()` for "submitted or accepted".
- `DeliveryNotice` gains `supplier_name`; `DeliveryLine` gains `item_ref` and
  `arrived` (with `to_come()`).
- Staff decide a notice and its freight bills on the notice's own page. The
  list page no longer opens a notice in place; link to
  `delivery_notice_path(id)`.
- To be told about new notices, subscribe to
  `supply_chain/purchasing.delivery_notice_submitted` version 1 from another
  Domain, or hold `supply-chain.purchasing.orders.receive` for the bell.

## Database

Migration `supply-chain-purchasing-001-suppliers-tax-codes` creates
`supply_chain_purchasing_suppliers` and `supply_chain_purchasing_tax_codes`
as Bilimbi's schema leaves them, with the `(id, company_id)` unique pairs
the request and order tables reference through composite foreign keys.
Migration `supply-chain-purchasing-002-requests-orders` creates the
`requests`, `request_lines`, `request_events`, `orders`,
`order_amendments`, `order_lines` and `order_events` tables (all prefixed
`supply_chain_purchasing_`) at the end state of Bilimbi's two migrations:
the database numbers requests, orders and amendments without gaps; a
request or order changes only by an allowed status transition once it
leaves draft, and its lines are then frozen (an order's lines then change
only by an amendment, a receipt or a posted purchase return, and a received
quantity may exceed the ordered one); history rows and amendments are append-only; and a deferred
constraint trigger refuses a commit that created, transitioned or amended a
request or order without its history or amendment row.
PostgreSQL enforces the rules the facade checks, so no other writer can
break them: triggers refuse DELETE and TRUNCATE on both tables and refuse a
change to a row's company or code; rates are checked between 0 and 100 and
country codes against `^[A-Z]{2}$`. The two trigger functions
(`supply_chain_purchasing_refuse_change`, `_keep_identity`) are shared by
every later Purchasing table. Each later schema change is a new numbered
migration; an applied file is never edited. Migration
`supply-chain-purchasing-004-agreements-returns-fields` adds supplier price
agreements, purchase returns (header, lines and history) and `custom_fields`
on requests and orders, plus `price_agreement_id` on an order line.
Agreements and returns are not deleted. An agreement keeps its supplier,
item and currency. A return keeps its company, number, order and creator,
and its lines change only while it is a draft. Whether two agreements
overlap is the facade check on `create_price_agreement` and
`update_price_agreement`, under the company lock, not a table constraint.
Migration `supply-chain-purchasing-009-price-agreement-max-quantity` adds the
optional `max_quantity` (the price applies below it; checked above `min_quantity`) and
the ordering index for paged reads. Migration
`supply-chain-purchasing-010-kept-money` writes down, once, the totals shown
by every order past draft and the amount text of every approval round then
open, so rounding changes neither; both tables refuse later writes.

## Seams

- **Receiving** (`supply_chain/receiving`, the sibling module of this Domain)
  depends on this module through the descriptor and the Cargo manifest, as
  Bilimbi does, and calls the facade's `record_receipt_in`/`reverse_receipt_in`
  under `supply-chain.purchasing.orders.receive` in its own posting
  transaction. `receipt_source_on` (and `receipt_source`) reads the order
  snapshot under Purchasing `view` or, for non-opening sent and partially
  received orders, `supply-chain.purchasing.orders.receive`, and
  `order_receipt_state_on` reads order status and current lines'
  received quantities under `supply-chain.purchasing.orders.receive` for
  reversal previews. The write methods verify that the transaction's tenant, actor and
  impersonator match the sealed scope, reauthorize and lock the writable
  company. They never commit: the caller rolls back on every refusal/error.
  The pool-owning `record_receipt`/`reverse_receipt` wrappers remain available.
- **Order line port.** Bilimbi's Payables read an order line through the
  runtime seam `OrderSource`. The existing optional port
  `supply_chain/purchasing.order_line` (`base/ports`) remains compatible for same-domain callers on their own client and sealed scope. Cross-domain matching uses the events below instead. The provider checks
  `supply-chain.purchasing.view` for the caller's actor and company exactly
  as `get_order_line` does.
  - Request: `{"company_id": <integer>, "line_id": <integer>}`, nothing else
    (another shape is `Invalid`).
  - Answer: the line, `{"id", "line_number", "description",
    "external_item_ref", "quantity", "unit", "unit_price", "tax_code_id",
    "tax_rate", "received_quantity", "amendment_id",
    "superseded_by_amendment_id", "price_agreement_id", "line_total", "tax_amount"}`, with its
    order's `"order_id"`, `"order_number"`, `"order_status"`,
    `"supplier_id"` and `"currency_code"`. Decimals are strings; absent
    values are `null`. A line of no order of the company is `NotFound`.
- **Domain events.** Finance Payables (NP2) can copy the order facts below and Receiving's `supply_chain/receiving.*` facts into its own projection. Cross-domain consumers use these events, not the legacy order-line port or SQL on Purchasing's tables.
- **Inventory** can match [returned goods](#goods-returned-v1) to receipts by
  order line. Purchasing never resolves a line's free-form `external_item_ref`
  against an inventory catalogue.
- **Request submit guards.** Extensions contribute a [`RequestSubmitGuard`](src/request_guard.rs)
  under `REQUEST_SUBMIT_GUARDS` (`"supply_chain/purchasing.request_submit_guards"`)
  to validate a draft purchase request before submission. Every contributed guard
  runs in deterministic module/ID order inside both preview (`supply_chain.purchasing.request.submit`)
  and `submit_request` on the caller's read connection or write transaction
  (`bilibi_ports::PortClient`). Returning `Ok(Err(message))` refuses the submission
  with `Refusal::SubmitRefused(message)`.

## Goods returned v1

Purchasing records one `supply_chain/purchasing.goods_returned` event per
posted return line after the order snapshots, in the same transaction.
Direct posting and final Workflow approval both publish it. Drafts, pending
approvals, refusals, cancellations and receipt reversals publish none.

The subject is `order:<order_id>`. Deduplicate deliveries by tenant, publisher
and key `goods-returned:<return_id>:line:<return_line_id>`. Each payload
stands alone.

```json
{
  "company_id": 7, "order_id": 42, "order_line_id": 91,
  "return_id": 13, "return_number": 5, "return_line_id": 27,
  "quantity": "1.2345", "unit": "box"
}
```

`quantity` is the positive amount sent back in the order line's `unit`, as an
exact decimal string with up to four places. The order snapshot separately
reports the remaining received quantity. Inventory needs a subscriber to
reduce stock against receipts for this tenant, company and order line.
Receiving and Purchasing publish independently, so a return may arrive
before its receipts. Hold unmatched returns for reconciliation.

## Order events v1

Purchasing publishes three kinds of order snapshot. Each facade write records its events on the same `MutationTransaction`, under the writable company and order locks; order rows, history, amendments, audit and outbox commit or roll back together. This includes the reviewed amendment operation and Receiving's caller-owned receipt transactions. Publication failures forbid commit even if a caller catches the error. The publisher has no Finance dependency, subscriber or cross-domain call.

| Event name | When recorded |
| --- | --- |
| `supply_chain/purchasing.order_status_changed` | Every actual transition between existing statuses (submit, return, approve, send, cancel, manual close, amendment resubmission, receipt-driven partial/full receipt, reopening on reversal or posted purchase return), and every receipt, reversal or posted purchase return that changes received quantities without changing order status |
| `supply_chain/purchasing.order_approved` | Each direct confirmation or Workflow approval, including a changed-line amendment |
| `supply_chain/purchasing.order_amended` | Every amendment, including status-preserving header or delivery-date changes: even identical replacement lines have new identities |

Initial draft creation and draft editing publish nothing. An [opening order](#opening-orders) never publishes, whatever happens to it. Refused/unauthorized writes publish nothing. Receipts, reversals and posted purchase returns that change line `received_quantity` without changing status still publish `order_status_changed` with the updated net `received_quantity` on every line. Approval records all `order_status_changed` parts before all `order_approved` parts; a resubmitting amendment records all status parts before all amendment parts. Amendments that change only header facts or delivery dates emit only `order_amended`. Every part describes the final post-operation state, including receipt quantities after a reversal or return.

All three use version **1** and subject **`order:<order_id>`**. The Base envelope carries tenant, publisher, event name/version, idempotency key and recording time. The payload is:

```json
{
  "company_id": 12,
  "order_id": 42,
  "order_number": 7,
  "supplier_id": 9,
  "supplier_party_kind": "company",
  "supplier_party_id": 17,
  "currency_code": "MYR",
  "order_status": "submitted",
  "expected_on": "2027-01-15",
  "subtotal": "77.06",
  "tax_total": "4.62",
  "total": "81.68",
  "from_status": "approved",
  "amendment_count": 1,
  "order_event_id": 81,
  "amendment_id": 16,
  "snapshot_key": "amendment:16",
  "part_index": 1,
  "part_count": 2,
  "lines": [{
    "id": 101,
    "external_item_ref": "Ev-B/02",
    "requested_on": "2027-01-10",
    "confirmed_on": "2027-01-12",
    "quantity": "3.2500",
    "unit_price": "17.1250",
    "line_total": "55.66",
    "tax_amount": "3.34",
    "currency_code": "MYR",
    "order_status": "submitted",
    "superseded_by_amendment_id": 16,
    "unit": "box",
    "received_quantity": "0",
    "already_billed_quantity": "1.1250"
  }]
}
```

- IDs and counts are JSON integers. Quantities and prices are exact decimal strings (up to four decimal places), and order and line amounts (`subtotal`, `tax_total`, `total`, `line_total`, `tax_amount`) are exact decimal strings rounded to the currency's decimals under [Totals](#purchase-orders) (absent on earlier v1 events); consumers must not depend on trailing zeroes. Absent cause/supersession IDs are JSON `null`. Currency, units and supplier IDs are company data. Statuses are the facade's fixed status names.
- `already_billed_quantity` is the quantity billed **before entry**, independent of `received_quantity`. Treat it as zero on older v1 events. Replace the stored value on each snapshot. Count it once alongside net bills posted locally when checking both ordered and received quantities. For example, 4 received and 3.1251 already billed leave 0.8749 before local bills and tolerances. This snapshot can arrive before the opening receipts.
- `order_event_id` identifies the newly appended status-history row, or is `null` for a status-preserving amendment or an unchanged-status receipt/return snapshot. `amendment_id` identifies the amendment made by this operation, or is `null` otherwise. `from_status` is the status before this operation, equal to `order_status` on a status-preserving amendment or unchanged-status receipt/return snapshot. `amendment_count` is the resulting order count.
- Each snapshot includes **all retained line generations**, current and superseded, ordered by line ID. Thus later closing/cancellation facts also update the order status attached to old line IDs. A superseded line retains its own quantity, price, `line_total` and `tax_amount`, and identifies the amendment that replaced it. New lines have a null `superseded_by_amendment_id`.
- One line is recorded per part (`lines` contains one object), keeping even large orders inside Base's payload bounds. `part_index` is 1-based across retained IDs, not the reused business line numbers; `part_count` is the snapshot's total parts. Cancelling an empty draft emits one part with `lines: []`, `part_index: 1`, `part_count: 1`.
- `snapshot_key` is `status:<order_event_id>`, `approved:<order_event_id>`, `amendment:<amendment_id>`, `return:<return_id>` (for a return that keeps status unchanged), or `received:<seq>` (for a receipt or reversal that keeps status unchanged), respectively. The Base idempotency key is `<snapshot_key>:line:<line_id>` (line `0` for the empty part). Together with tenant and publisher it identifies one immutable fact. Repeated API calls are still judged by the facade's transition/count rules, not treated as new approvals or amendments.
- These are lifecycle snapshots, not a continuously updated draft mirror. A returned draft can delete/replace lines without an amendment. Consumers needing exact snapshot membership must reconcile all parts of a completed batch, identified by tenant, publisher, event name and `snapshot_key`. Commit/stage incomplete parts successfully: refusing an early part while waiting for later parts would block them behind it.
- Delivery is at least once and ordered per subscriber, tenant, **publisher** and subject. Using `order:<id>` in both Purchasing and Receiving does not order the two publishers together; Payables must tolerate a receipt arriving before its order fact. New subscribers replay retained events through Base Events; an absent Finance subscriber does not block Purchasing. Consumers own their serde types and projection; the JSON contract is the only dependency. See the Platform's `apps/base/events/README.md` for delivery, grants and replay.

### Upgrade notes for agents

Keep subscribing to version 1 of all three order events. Copy each line’s
`external_item_ref` (up to 100 characters) exactly as saved, including case.
Each superseded line keeps its own reference. For an outstanding line, use
`confirmed_on`, then `requested_on`, then the order’s `expected_on` as the
delivery date (`YYYY-MM-DD`). All four fields are null when unset and absent
on earlier v1 events. Treat either as unknown. Replaying an old event cannot
recover these values. A later snapshot supplies them for the same line ID.

Read `lines[].line_total` for the line amount before tax at the agreed
price and `lines[].tax_amount` for its tax. Each superseded line keeps its
own amounts. To show the order page’s figures, read `subtotal`, `tax_total`
and `total` once per snapshot.
Every part repeats these current order amounts, including parts for replaced
lines. Use `total` as published because older orders can retain a total that
differs from the sum of rounded lines.

Existing readers can ignore the additions. Make the five amount fields optional
when reading earlier v1 events. Replaying those events leaves the amounts
unknown until a new snapshot arrives. No migration is required.

### Refresh existing order suppliers

Each snapshot includes the supplier’s Core `supplier_party_kind` (company or person) and `supplier_party_id`. Both can be null for suppliers recorded before Core links and absent on earlier v1 events. Match by these IDs within the buying company, never by name or code.

For an upgrade, run `supply_chain.purchasing.order.refresh_suppliers` with `company_id` and Purchasing view and configuration rights. Pass each non-null `record.next_after` as `after` on the next call. Each page covers up to 100 existing non-draft orders, excluding openings. The reviewed write reads the identities again under the company lock. It emits `supply_chain/purchasing.supplier_registered` v1 with the same supplier fields plus `order_id`, on subject `order:<id>`. Consumers can fill missing links even when the original events have expired. Rerunning the refresh publishes fresh identity facts without replaying approvals, receipts or quantities.

`record.unlinked_order_ids` lists orders whose supplier has no Core identity. [Link each supplier](#suppliers-and-tax-codes) from Suppliers (**Link vendor**) or `supply_chain.purchasing.supplier.update`; that fills the links on its open orders, and running the refresh again covers closed and cancelled ones. The refresh itself accepts no caller-supplied identity.

## Reviewed amendment contract

`supply_chain.purchasing.order.amend` requires `supply-chain.purchasing.view` and `supply-chain.purchasing.orders.manage`. Describe the operation and read guide `supply_chain.purchasing.order` before constructing a plan. Direct operation calls never write.

Required input is `company_id`, `order_id`, `expected_amendment_count` (the order's current count, initially 0), `reason` and the complete replacement `lines`. Each line requires `description`, `quantity`, `unit` and `unit_price`, with optional `external_item_ref`, `unit_weight`, `tax_code_id`, `requested_on` and `confirmed_on`. A blank `unit_price` is filled from an active price agreement, as on a draft line. Decimals are strings, not JSON numbers; the facade validates precision and bounds. Omitted line tax means no tax. Optional `reference`, `notes` and `expected_on` preserve current values when omitted and clear them when blank; dates are `YYYY-MM-DD`. Optional `expected_pricing` takes `pricing_revision` from a prior preview to fence tax rates and agreement prices. Unknown fields and `null` inputs are refused. Supplier, currency, request link, actors, line identities, received quantities and already-billed quantities cannot be supplied.

Preview validates the same rules as write without business mutations and shows normalized replacement facts, resolved tax rates, matched `price_agreement_id`, `pricing_revision`, existing line identities, and whether Workflow approval and sending again are required. Approved, sent and returned amended orders qualify. Every amendment replaces the current line identities, even if their business values are numerically unchanged. Line changes other than delivery dates require `supply-chain.purchasing.direct.approve` to confirm the new revision directly when no purchase-order rule is published, or submit it to Workflow when a rule is published; header or delivery-date changes alone on approved or sent orders preserve status. Obtain the person's consent to the review, then write the identical ordered inputs. The result contains `record` with the saved header, current lines, exact decimal totals and lifecycle actors. The result carries record data; the order is available at `/supply-chain/purchase-orders/{id}`.

Preview and commit authorize through Core Company and take the writable company lock on the plan connection. Commit also locks the order and captures changes through the facade on the plan's transaction. The write resolves current tax rates under the lock. If a rate changes after preview, review the amendment again to see the current totals.

Commit checks `expected_amendment_count` (and `expected_pricing` when supplied) under lock. Two amendments to the same order in one plan cause the second to fail and roll back the whole plan, including audit and code consumption. Use separate reviewed plans. For AI Connect, business refusals use the facade's wording and line errors use zero-based paths such as `lines.0.quantity`. A missing order returns `not_found`. A stale amendment count or pricing revision returns a conflict with reason `record_changed`.

See the [domain walkthrough](../README.md#walkthrough) for the amendment and shared-operation checks.

## Pages and menu

The Supply chain menu (`supply_chain`, order 55) offers Purchase requests
(`/supply-chain/purchase-requests`), Purchase orders
(`/supply-chain/purchase-orders`), Price agreements
(`/supply-chain/price-agreements`), Purchase returns
(`/supply-chain/purchase-returns`), Suppliers (`/supply-chain/suppliers`)
and Delivery notices (`/supply-chain/delivery-notices`) to accounts holding
the corresponding read grant. One delivery notice has its own page at
`/supply-chain/delivery-notices/{id}`, which also opens with
`supply-chain.purchasing.orders.receive` alone. Purchasing also contributes the `Warehouse`
(`supply_chain.warehouse`) group under `Supply chain` for
[Receiving](../receiving/README.md#pages-and-menu) and
[Warehouse](../warehouse/README.md#pages-menu-and-ai-connect) daily pages. Purchase requests uses `supply-chain.purchasing.requests.view`.
The other Purchasing pages use `supply-chain.purchasing.view`. Approved and sent orders offer **Amend** on the order
detail. A partially received or closed order offers **Return goods**, which
opens the purchase-return form for that order. The module contributes these
pages through service `supply_chain/purchasing.pages`. Supplier, tax code, request, order,
amendment, price agreement and purchase return writes name the operation
the page and AI Connect share. Search opens one purchase request at
`/supply-chain/purchase-requests/{id}` and one purchase order at
`/supply-chain/purchase-orders/{id}`; neither address is a second menu item.
The pages list each operating company covered by both desk access and the role. The current desk
sets the default company for filtering and creating records. See
[Authorization and company scope](#authorization-and-company-scope) for
access to **Approval rules**. A request's row and page controls
follow the reader's capabilities in the company that owns it. Each page reads the write's
capability again on every write-shaped event, and the operation checks it
once more; a refusal or a lost grant is a flash with Bilimbi's sentence,
never a cleared page.

In AI Connect, find the list and detail operations under `supply_chain.purchasing`.
They use the same read grants as the pages. `request.list` returns summary
`records` and the `total` visible matches for a company. Filter by `status`
or `search` the number, title, category or line description. The first page
shows up to 100 requests, newest number first. Increase `offset` by the
number of rows returned to continue with the same filters, sort and `limit`.
Pass `company_id` and the row's `id` as `request_id` to `request.get` for
the justification and lines, including quantities, units and estimated prices.
A requester without purchasing view sees only their own requests in both reads.
Use `request.update` with the draft's `revision` as `expected_revision`.
Omitted fields keep their values. Supplying `lines` replaces the full list.

`request.submit` and `request.cancel` return the list summary fields. Preview `request.submit`, `order.submit` or `return.submit`
and commit the unchanged operation after approval. AI Connect keeps the
reviewed value with the plan or card and checks it again before saving.
Leave `expected` out of the input. A change to the record or approval rule
requires a fresh review. When `notify_confirmers` is true, the order goes to
staff for confirmation. Otherwise, `requires_approval` tells you whether
the record goes to Workflow or completes directly.
Use `request.approval.*`, `order.approval.*` and `return.approval.*`
(`.decide`, `.recall` and `.rules`) for Workflow review and company rules. See
[Authorization and company scope](#authorization-and-company-scope) for rule permissions.
`order.get` returns a purchase order's lines, totals, `revision`, status
history (`events`), `amendments`, and `email_status` while approved. To
edit a draft (`order.update`), [email](#email-an-approved-order), mark sent, close or cancel an order, use
`revision` from `order.list` or `order.get` as `expected_revision`. For
`order.create`, `order.create_from_request`, `order.update` (when replacing lines) and `order.amend`, pass `pricing_revision` from preview as
`expected_pricing` to fence tax rates, agreement prices and the approval rule. If the revision or pricing is stale, review the current
record before trying again. See the [shared write requirements](../README.md#mount).

- **Suppliers** (Bilimbi `SuppliersLive`): the suppliers and tax codes, each
  a FlexTable paged in the database (25, 50 or 100 rows; the tax codes' query
  names carry a `tax_` prefix; sort on every column runs in its SQL read),
  with the New supplier and New tax code forms, Deactivate/Activate per row,
  and Link vendor on a supplier with no Core party. Supplier changes require `suppliers.manage` (adding a supplier
  also needs [Core's vendor rights](#suppliers-and-tax-codes)). Tax changes require
  `configuration.manage`. A toggle pressed on an
  [out-of-date page is refused](#suppliers-and-tax-codes).
- **Purchase requests** (Bilimbi `RequestsLive`): the New purchase request
  form (title, needed-by date, currency, category, justification and the shared
  line editor described under Purchase orders, with description, quantity, unit,
  optional estimated unit price and item reference per line and pasted row; any
  row with something typed in it is sent whole, so a missing description or unit
  is refused under that line), status tabs (`?status=`, `all` by default),
  the requests FlexTable, searched and paged in SQL (25, 50 or 100 rows; search matches number, title, category or a line description; newest number first), showing linked orders and their statuses in the Orders column, and per row a single action: **Open approval** linking to `/workflow/approvals/{id}` (submitted in Workflow), or an action opening the request action modal (`request_action_dialog.html`) with **Confirm request** or **Send for approval** (draft or unlinked submitted, depending on whether the company has a published request-approval rule), **Create order** / **Create another order** with a supplier and prefilled currency (the request's currency when it has one, otherwise the supplier's own currency or the buying company's, and still changeable) (approved) and **Cancel request** with a reason (draft, submitted outside Workflow approval, approved). Confirm/Send and Cancel wait for the shared confirmation dialog, which acts on the action it holds.
  Create order navigates to `/supply-chain/purchase-orders/{id}` and carries Bilimbi's success flash to the destination.

- **Purchase orders** (Bilimbi `OrdersLive`): status tabs (`?status=`, `all` by default), the orders FlexTable with reference, **Next due** ([Delivery dates](#delivery-dates)) and **Default date** columns, searched and paged in SQL (number, reference, opening reference or supplier; 25, 50 or 100 rows; newest number first), and the New purchase order form with active supplier and tax-code choices, currency (the supplier's own currency when that company recorded one, otherwise the buying company's, and still changeable), reference, expected delivery, notes and any custom fields the tenant defined for purchase orders. Choosing an item reference fills an empty description, unit and unit price from that supplier's latest approved order for the item (using an active price agreement when one applies), and fills the currency while no line has a price and the field is empty or still holds a suggested or auto-filled currency. Once any line has a price, the order currency stays as it is and a line with no price in that currency stays blank. The item list includes those earlier items and the current agreements. The form uses the shared line editor (`src/web/line_editor.rs`): it starts with one line row; **Add line** and each row's **Remove** change the draft on the server, and **Paste lines from a spreadsheet** adds one line per pasted row (cells separated by tabs: description, item reference, quantity, unit, unit price, tax code, requested date, confirmed date; dates use `YYYY-MM-DD` and unreadable dates are refused before changing the draft), after any rows still empty are dropped. A draft holds up to 200 lines. Each line keeps its price-agreement hint. A blank unit price is filled as described under [Purchase orders](#purchase-orders). A blank row is ignored. A refused form, including a refused paste, keeps every typed value; a saved draft navigates to its detail with the success flash. The purchase return dialog is separate code and lists one quantity box per received order line, so it has no line limit.
- **Price agreements**: one list of effective-dated unit prices (showing minimum and optional "Below quantity"), searched and paged in SQL (supplier or item reference; 25, 50 or 100 rows). The form asks for supplier, item reference, currency, minimum quantity, optional "Below quantity" (the price applies below it), unit price and the dates it applies. The active switch turns a price off without deleting it, and that inactive row no longer blocks a new overlapping agreement. An active overlap is still refused. Writing needs `supply-chain.purchasing.configuration.manage`.
- **Purchase returns** (`/supply-chain/purchase-returns` and `/supply-chain/purchase-returns/{id}`). Search by return number, order number or reason, with 25, 50 or 100 rows per page and newest number first. The list and detail link to the purchase order. Open **Return goods** on the order or enter its number on the form, then fill in quantities for the received lines you want to return. Refreshing the form updates received quantities and shows newly received lines. While the order remains eligible, a line with an entered quantity stays visible even if its received quantity falls to zero. The detail page mounts registered `EMBEDS` contributions for `EmbedContext::Record { kind: "supply_chain/purchasing.return" }` below its sections, passing `id`, `company_id`, `status` and `panel` in `request.path`.

  With `orders.manage`, a draft or unlinked submitted return offers **Cancel return**. When quantities are available, it offers **Post return** with no published rule or **Send for approval** with a published rule. When a shortage blocks submission, the page shows the order line and the available and requested quantities in place of the submit action. A pending return shows **Waiting for approval**. Its Workflow summary shows a shortage under **Cannot post**.

  **Open approval** links to the Workflow round wherever a link is recorded, including after a decision. A posted return shows **Posted by** for direct posting or **Approved by** for Workflow approval. See [return handling](#purchase-returns) for status and quantity effects.
- **Purchase request**: opened from record search, the request number or a notification. A draft offers **Edit** with its existing fields, lines and spreadsheet paste, including after recall. The page also offers the same actions as the list's action modal (`web/request_actions.rs`: **Confirm request** when no rule is published, **Send for approval** when a rule is published, **Create order** when approved, and **Cancel request** when open and not waiting in Workflow), and shows the title, status, who requested it, who confirmed or decided it and why, category, estimated total, Workflow approval link (**Open approval** when present), lines (with estimated unit price) and custom field values. The list and record show linked orders and their statuses. After the first order, **Create order** becomes **Create another order**. The list remains the only menu item. Custom fields on the new-request form are the tenant's fields for `purchase_request`.
- **Purchase order** (Bilimbi `OrderLive`): header and facts (including expected charges and who confirmed or approved the order), custom field values by their labels, current lines and received quantities, totals, history with actors and policy-formatted timestamps, and recorded amendments with added/replaced line counts. Lines and amendments use FlexTables with independent `lines_` and `amendments_` sort query names, column settings and compact mode. Status history is a folded card using the shared History timeline, grouped by day in the selected time mode (Local uses the browser’s time zone, Company the company’s, and UTC uses UTC), showing each status, who did it, any status change and the reason; exact times with their zone are in each entry’s details. Draft orders offer **Edit draft** (using the shared line editor, searchable supplier and currency comboboxes, price-agreement hints, the same item fill as the new-order form, spreadsheet paste and `supply_chain.purchasing.order.update`, preserving existing expected charges), and **Confirm order** for direct confirmers without a published rule, or **Send for approval** for other buyers and companies with a rule; orders linked to Workflow offer **Open approval** (`/workflow/approvals/{id}`); approved orders offer **Email supplier** and **Mark as sent**; non-opening sent and partially received orders offer **Receive goods** (`/supply-chain/receive?order={id}`) when the reader holds both `supply-chain.receiving.view` and `supply-chain.receiving.receipts.manage` in the order's company, or show "Receiving records the goods for this order." otherwise; sent and partially received orders offer **Close**. Nonfinal orders not waiting in Workflow offer **Cancel order** with `orders.cancel` and the authority that matches the history. A reviewed order needs `orders.approve`. Other orders need `orders.manage`. The facade refuses cancellation after receipts. Every transition waits for a server-held confirmation and rechecks its capability when confirmed. Terminal orders retain their history and show the final-status sentence; readers without either write capability see the withheld-control sentence. Missing or other-company records show the unavailable state. Record links and detail announcements support workspace following. The order detail also mounts registered `EMBEDS` contributions for `EmbedContext::Record { kind: "supply_chain/purchasing.order" }` admitted for the viewer (`Access`): `slot: "record.purchasing_order.actions"` mounts inside the header actions via `LivePanelAnchor`, and other slots mount below the sections via `LivePanelStack` (receiving `id`, `company_id`, `status`, and `panel` in `request.path`).

The new-record forms (supplier, tax code, purchase request, purchase order, price agreement and purchase return) open from the header and close on Cancel, Escape or a saved record. They are not left on the page above the list. Forms pass text to the shared operation intact because validation counts Unicode codepoints. Oversized optional fields receive the same refusal as facade calls. Draft line grids scroll within the form at phone widths.

Lists show each operating company covered by both desk access and the role, with a Company column and a filter whose empty choice is All companies. A current desk only pre-selects that filter and a new record. Creating a supplier, tax code, purchase request, price agreement or purchase return asks for a company. Every operation rechecks that company and its capability.

### Amend an order on its record page

Open an approved or sent purchase order and choose **Amend**. The form starts with its current supplier reference, expected delivery, notes and every current line. Enter a reason, change the headers or lines, and use **Add line** or **Remove line** as needed. No five-line limit is imposed. Supplier, currency and the request link stay fixed.

Choose **Review amendment** to see the current and proposed order, resolved tax rates, replacement lines and whether fresh approval and sending are required. **Confirm amendment** writes exactly those reviewed operations; **Back to changes** discards the review so the edited form must be reviewed again. **Cancel**, Escape and closing the dialog discard the editor without changing the order. A stale review requires a new review; a refused write preserves the form and changes no business records.

The page keeps the reviewed input on the server and uses the
[reviewed amendment contract](#reviewed-amendment-contract) to confirm it.
The editor stays on the order detail page.

For browser and agent proof, start a mounted Platform with `./bilibi start` against an empty disposable database, then run the following against that same database with the launcher's development keys available:

```sh
BILIBI_AMENDMENT_PROOF=disposable cargo run -p bilibi-supply-chain-walkthrough --bin amendment-page
```

This fixture uses the launcher's `ai@agent.my` administrator, creates a second approver through User's account service, and leaves an approved six-line order for browser checks. It also proves the amendment operation refuses a direct write, previews without changing the order, commits a header-only amendment with all six lines, and refuses replay. Open its printed order path as `ai@agent.my` / `bilibi-dev`; check a missing-reason refusal, cancel an edited draft and a review, then confirm a header amendment. Change a line in a second amendment to verify that the order returns to submitted for someone else to approve. Never run the fixture against a database you intend to keep.

## Tenant follow-up rules

`supply_chain/purchasing.order_approved` is offered as a Watchers trigger over `supply_chain_rule_orders` (`id`, `company_id`, `revision`, `status`, `label`, `currency`, `opening`, `opening_reference`). `supply_chain.purchasing.order.follow_up` creates a private Core activity on the approved purchase order, using `record_id`, `expected_revision`, `assignee_user_id` and `title`. The operation rechecks `supply-chain.purchasing.view` and `supply-chain.purchasing.followup.manage`, the writable company, current revision and approved status under the source locks. It approves, sends and amends nothing.

The new `rule_revision` column advances on every source-row update, independently of the amendment count. `watchers` holds the two Purchasing keys above, `watchers.run.execute` and `core.activity.system.create` as installed, and event delivery (`domain-events`) is on unless withdrawn. The human approving or re-enabling the watcher must also hold `core.activity.manage` with All reach; this does not grant the principal that permission. Draft and approve a watcher through Base Watchers; select the company with a `company_id` condition when needed. The recipient must be active with a desk in the source company. Only repeated execution of the same watcher action for one immutable logical event shares a task; different watchers, separate events and manual requests create independent tasks, including requests made after an earlier task is deleted (Platform `apps/core/activity/README.md`, Follow-up operations).

Run the mounted proof on a fresh disposable database with `DATABASE_URL=… ./fixtures/walkthrough/watchers-followup.sh` from this Domain. The companion Platform example drives Base Watchers, Events and Queue, checks one private task per watcher and logical event (including multipart events), independent watchers and manual requests, and retry after the task commits, and refuses stale revisions and a foreign recipient.

## Multi-stage purchase-request approval rules

Purchase requests integrate with Platform `base/workflow` shared approvals under subject and case key `supply_chain.purchase_request`.

- **Routing facts:** Requests accept optional `currency_code` (checked via `core/currency`), optional `category` (company data, at most 100 characters, defaulting to `"general"` in Workflow facts when omitted) and per-line `estimated_unit_price` (`numeric(20, 4)`, non-negative). Workflow routes on `amount` (`ApprovalFactKind::Money`, the estimated total the page shows: each line's `quantity * estimated_unit_price` rounded to the decimals of the request currency, or of the company base currency, then added) and `category` (`ApprovalFactKind::Code`).
- **Company rules:** Configure stages and conditional rules (for example by amount threshold or category) through [**Approval rules**](#authorization-and-company-scope) or `supply_chain.purchasing.request.approval.rules`. Decisions, temporary cover, recall and exception reviews use the static Workflow contracts `supply_chain.purchasing.request.approval.decide`, `.delegate`, `.revoke`, `.recall` and `.review`.
- **Execution:** With no published purchase-request approval rule (`ApprovalAdapter::optional_approval`), `submit_request` confirms the draft directly to `approved` in one step without creating a fictional second approver or sending a Purchasing notification. When a company has published approval rules, `submit_request` resolves the request currency (or the company's base currency, refusing if neither is set), submits the request into `base/workflow` inside the same `MutationTransaction`, stores `approval_request_id`, and refuses `cancel_request` bypass (`Refusal::ManagedByWorkflow`). Distinct approvers across stages and preparer independence are enforced by Workflow; final approval moves the request to `approved`, rejection moves it to `rejected` with the reason, and recall returns it to `draft` with an incremented `version` for editing and resubmission.
- **Order landed-cost inputs:** Order lines accept optional `unit_weight` (`numeric(20, 4)`, non-negative) and draft orders accept optional expected freight/handling `charges` (`description`, `charge_type`, `supplier_id`, `currency_code`, `amount`, `allocation_method` in `value` | `quantity` | `weight`). `supply_chain/receiving` snapshots the order's `currency_code` and each line's `unit_price` and `unit_weight` onto goods receipts.
