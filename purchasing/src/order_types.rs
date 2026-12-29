//! The purchase order records and inputs the facade exchanges (Bilimbi's
//! `Order`, `OrderLine`, `OrderEvent` and `OrderAmendment` views). Re-exported
//! from the crate root; the schema behind them stays private.
use crate::{Supplier, DEFAULT_LIMIT};
use rust_decimal::Decimal;
use std::time::SystemTime;

/// The statuses a purchase order moves through: the one fixed
/// classification, persisted under these names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderStatus {
    Draft,
    Submitted,
    Approved,
    Sent,
    PartiallyReceived,
    Closed,
    Cancelled,
}
impl OrderStatus {
    pub const ALL: [Self; 7] = [
        Self::Draft,
        Self::Submitted,
        Self::Approved,
        Self::Sent,
        Self::PartiallyReceived,
        Self::Closed,
        Self::Cancelled,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::Approved => "approved",
            Self::Sent => "sent",
            Self::PartiallyReceived => "partially_received",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
    /// Whether an order in this status is open for delivery from the supplier.
    pub fn is_open_delivery(self) -> bool {
        matches!(self, Self::Sent | Self::PartiallyReceived)
    }
}

/// A purchase order: its header, the supplier it names, the number of the
/// request it was ordered from, its current lines with totals, and (from
/// [`crate::Purchasing::get_order`]) its status history and amendments, oldest
/// first. `expected_on` is an ISO date (`YYYY-MM-DD`). Totals are the sums
/// of the current lines' `line_total` and `tax_amount`, except on an order
/// that left draft before those were rounded, which keeps the totals it showed.
#[derive(Clone, Debug)]
pub struct Order {
    pub id: i64,
    /// The company that owns the order. Always positive on a stored order.
    pub company_id: i64,
    pub order_number: i64,
    pub status: OrderStatus,
    pub purchase_request_id: Option<i64>,
    pub purchase_request_number: Option<i64>,
    pub supplier_id: i64,
    pub supplier: Option<Supplier>,
    pub currency_code: String,
    /// The decimals its money is rounded to and shown with.
    pub minor_units: u32,
    pub reference: Option<String>,
    pub deliver_to: Option<String>,
    pub notes: Option<String>,
    pub expected_on: Option<String>,
    pub amendment_count: i32,
    pub version: i64,
    pub approval_request_id: Option<i64>,
    pub approval_pending: bool,
    pub confirmation_requested: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub submitted_by_user_id: Option<i64>,
    pub submitted_at: Option<SystemTime>,
    pub approved_by_user_id: Option<i64>,
    pub approved_at: Option<SystemTime>,
    pub sent_at: Option<SystemTime>,
    pub closed_at: Option<SystemTime>,
    pub cancelled_at: Option<SystemTime>,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    pub lines: Vec<OrderLine>,
    pub subtotal: Decimal,
    pub tax_total: Decimal,
    pub total: Decimal,
    pub events: Vec<OrderEvent>,
    pub amendments: Vec<Amendment>,
    /// Optional expected freight/handling charges attached to this order.
    pub charges: Vec<OrderCharge>,
    /// Tenant-defined values for record type `purchase_order`.
    pub custom_fields: serde_json::Map<String, serde_json::Value>,
    /// Finished before the company started here. It publishes no order event,
    /// takes no normal goods receipt or purchase return and is never amended.
    pub opening: bool,
    /// The reference of an opening order, unique in the company.
    pub opening_reference: Option<String>,
}
impl Order {
    /// Current lines still awaiting delivery, earliest known date first.
    /// A short close ends the outstanding balance even if quantities differ.
    pub fn outstanding_lines(&self) -> Vec<(&OrderLine, Option<&str>)> {
        if self.opening || matches!(self.status, OrderStatus::Closed | OrderStatus::Cancelled) {
            return Vec::new();
        }
        let mut lines: Vec<_> = self
            .lines
            .iter()
            .filter(|l| l.superseded_by_amendment_id.is_none() && l.quantity > l.received_quantity)
            .map(|l| {
                (
                    l,
                    l.confirmed_on
                        .as_deref()
                        .or(l.requested_on.as_deref())
                        .or(self.expected_on.as_deref()),
                )
            })
            .collect();
        lines.sort_unstable_by_key(|(line, date)| (date.is_none(), *date, line.line_number));
        lines
    }

    /// Delivery is late only once sent, strictly after the first outstanding date.
    pub fn is_overdue_on(&self, today: jiff::civil::Date) -> bool {
        self.status.is_open_delivery()
            && self
                .outstanding_lines()
                .first()
                .and_then(|(_, date)| (*date)?.parse::<jiff::civil::Date>().ok())
                .is_some_and(|due| due < today)
    }
}

/// The purchase order list's delivery summary before paging. Dates count
/// once even if multiple outstanding lines share the same day.
#[derive(Clone, Debug)]
pub struct OrderDelivery {
    pub order: Order,
    pub next_due: Option<String>,
    pub distinct_dates: i64,
    pub missing_dates: i64,
    pub overdue_lines: i64,
}

/// How a landed-cost charge is allocated across received lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocationMethod {
    Value,
    Quantity,
    Weight,
}
impl AllocationMethod {
    pub const ALL: [Self; 3] = [Self::Value, Self::Quantity, Self::Weight];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Value => "value",
            Self::Quantity => "quantity",
            Self::Weight => "weight",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|m| m.as_str() == normalized)
    }
}

/// An expected freight, handling or similar charge attached to a purchase order.
#[derive(Clone, Debug)]
pub struct OrderCharge {
    pub id: i64,
    pub line_number: i32,
    pub description: String,
    pub charge_type: Option<String>,
    pub supplier_id: Option<i64>,
    pub currency_code: String,
    pub amount: Decimal,
    /// The decimals `amount` is shown with.
    pub minor_units: u32,
    pub allocation_method: AllocationMethod,
}

/// An expected charge submitted on a draft purchase order.
#[derive(Clone, Debug, Default)]
pub struct NewOrderCharge {
    pub description: String,
    pub charge_type: String,
    pub supplier_id: Option<i64>,
    pub currency_code: String,
    pub amount: String,
    pub allocation_method: String,
}

/// One order line: what is bought, how much, in which unit, at what price,
/// with an optional tax code whose rate the line snapshotted when written,
/// and how much has been received. `amendment_id` is the amendment that added
/// it; `superseded_by_amendment_id` the one that replaced it. `line_total` is
/// quantity times unit price, `tax_amount` that total times the rate, each
/// rounded to the currency's decimals.
#[derive(Clone, Debug)]
pub struct OrderLine {
    /// Optional ISO delivery dates (`YYYY-MM-DD`).
    pub requested_on: Option<String>,
    pub confirmed_on: Option<String>,
    pub id: i64,
    pub line_number: i32,
    pub description: String,
    pub external_item_ref: Option<String>,
    pub quantity: Decimal,
    pub unit: String,
    pub unit_price: Decimal,
    pub unit_weight: Option<Decimal>,
    pub tax_code_id: Option<i64>,
    pub tax_rate: Option<Decimal>,
    pub received_quantity: Decimal,
    /// Quantity billed before entry, independent of receipts and later bills.
    pub already_billed_quantity: Decimal,
    pub amendment_id: Option<i64>,
    pub superseded_by_amendment_id: Option<i64>,
    /// The supplier price agreement that filled a blank unit price, when one did.
    pub price_agreement_id: Option<i64>,
    pub line_total: Decimal,
    pub tax_amount: Decimal,
}

/// One append-only history row of an order, as [`crate::RequestEvent`] is
/// for a request.
#[derive(Clone, Debug)]
pub struct OrderEvent {
    pub id: i64,
    pub from_status: Option<OrderStatus>,
    pub to_status: OrderStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

/// One amendment of an approved or sent order: its number, reason and
/// author, the lines it added and the IDs of the lines it superseded.
#[derive(Clone, Debug)]
pub struct Amendment {
    pub id: i64,
    pub amendment_number: i32,
    pub reason: String,
    pub amended_by_user_id: i64,
    pub amended_by_impersonator_id: Option<i64>,
    pub occurred_at: SystemTime,
    pub lines: Vec<OrderLine>,
    pub superseded_line_ids: Vec<i64>,
}

/// One current or superseded order line with the facts another module
/// matches against (a supplier's bill line, a goods receipt line): the line
/// and its order's ID, number, status, supplier and currency.
#[derive(Clone, Debug)]
pub struct OrderLineFacts {
    pub line: OrderLine,
    pub order_id: i64,
    pub order_number: i64,
    pub order_status: OrderStatus,
    pub supplier_id: i64,
    pub currency_code: String,
}

/// An order as a form submits it: texts as typed, validated by the facade. A
/// draft may have no lines yet; submission needs at least one.
#[derive(Clone, Debug, Default)]
pub struct NewOrder {
    pub supplier_id: Option<i64>,
    pub currency_code: String,
    pub reference: String,
    pub deliver_to: String,
    pub notes: String,
    pub expected_on: String,
    pub lines: Vec<NewOrderLine>,
    /// Optional expected freight/handling charges attached to this draft order.
    pub charges: Vec<NewOrderCharge>,
    /// A patch of tenant-defined values. Empty stores nothing on create.
    pub custom_fields: serde_json::Map<String, serde_json::Value>,
}

/// A purchase order that finished before the company started here.
/// `opening_reference` names it in the previous system, so recording it again
/// returns the same order. Every line states its unit price.
#[derive(Clone, Debug, Default)]
pub struct NewOpeningOrder {
    pub opening_reference: String,
    pub supplier_id: Option<i64>,
    pub currency_code: String,
    pub reference: String,
    pub notes: String,
    pub expected_on: String,
    pub lines: Vec<NewOrderLine>,
}

#[derive(Clone, Debug)]
pub struct OpeningOrder {
    pub order: Order,
    /// The reference was already recorded with these facts; nothing changed.
    pub already_recorded: bool,
}

/// An order line as a form submits it; `quantity` and `unit_price` are the
/// texts typed, and `tax_code_id` names an active tax code of the company.
#[derive(Clone, Debug, Default)]
pub struct NewOrderLine {
    /// Optional ISO delivery dates. On replacement, omission keeps the date
    /// for the same goods on this line number. An explicit blank clears it.
    pub requested_on: Option<String>,
    pub confirmed_on: Option<String>,
    pub description: String,
    pub external_item_ref: String,
    pub quantity: String,
    /// For loaders creating an order in code. Blank means zero on creation.
    /// Leave blank on replacement to keep the line's billing history.
    pub already_billed_quantity: String,
    pub unit: String,
    pub unit_price: String,
    pub unit_weight: String,
    pub tax_code_id: Option<i64>,
}

/// A draft order made from an approved request: the header as for
/// [`NewOrder`], and `lines`, or `None` to copy the request's lines at
/// agreement prices, falling back to estimates.
#[derive(Clone, Debug, Default)]
pub struct OrderFromRequest {
    pub deliver_to: String,
    pub supplier_id: Option<i64>,
    pub currency_code: String,
    pub reference: String,
    pub notes: String,
    pub expected_on: String,
    pub lines: Option<Vec<NewOrderLine>>,
}

/// A change to a draft order: only the fields given change, and `lines`,
/// when given, replaces every line.
#[derive(Clone, Debug, Default)]
pub struct OrderChanges {
    pub supplier_id: Option<i64>,
    pub currency_code: Option<String>,
    pub reference: Option<String>,
    pub deliver_to: Option<String>,
    pub notes: Option<String>,
    pub expected_on: Option<String>,
    pub lines: Option<Vec<NewOrderLine>>,
    /// When given, replaces the draft order's expected charges.
    pub charges: Option<Vec<NewOrderCharge>>,
    /// A patch of tenant-defined values. Empty keeps the stored object.
    pub custom_fields: serde_json::Map<String, serde_json::Value>,
}

/// An amendment of an approved or sent order: a `reason` (required), the
/// lines that replace the current ones (at least one), and any `reference`,
/// `notes` or `expected_on` given (blank clears it).
#[derive(Clone, Debug, Default)]
pub struct OrderAmendment {
    pub reason: String,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub expected_on: Option<String>,
    pub lines: Vec<NewOrderLine>,
}

/// Goods received against, or taken back from, one current line of an order.
#[derive(Clone, Copy, Debug)]
pub struct ReceiptLine {
    pub line_id: i64,
    pub quantity: Decimal,
}

/// One current order line's received quantity, for checking a receipt reversal
/// without reading full order details.
#[derive(Clone, Copy, Debug)]
pub struct OrderLineReceived {
    pub id: i64,
    pub received_quantity: Decimal,
}

/// An order's status and current lines' received quantities, for checking a
/// receipt reversal under [`crate::RECEIVE_ORDERS`].
#[derive(Clone, Debug)]
pub struct OrderReceiptState {
    pub status: OrderStatus,
    pub lines: Vec<OrderLineReceived>,
}

/// Which orders [`crate::Purchasing::list_orders`] returns: one status or all,
/// one supplier or all, and at most `limit` (1 to [`crate::MAX_LIMIT`],
/// default [`DEFAULT_LIMIT`]).
#[derive(Clone, Copy, Debug)]
pub struct OrderQuery {
    pub status: Option<OrderStatus>,
    pub supplier_id: Option<i64>,
    pub limit: i64,
}
impl Default for OrderQuery {
    fn default() -> Self {
        Self {
            status: None,
            supplier_id: None,
            limit: DEFAULT_LIMIT,
        }
    }
}
