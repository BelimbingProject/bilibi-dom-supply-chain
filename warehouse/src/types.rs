//! Schema-free views, inputs and refusals of SupplyChain.Warehouse.
use rust_decimal::Decimal;
use std::{fmt, time::SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferStatus {
    Draft,
    PartiallyShipped,
    InTransit,
    PartiallyReceived,
    Received,
    Closed,
    Cancelled,
}

impl TransferStatus {
    pub const ALL: [Self; 7] = [
        Self::Draft,
        Self::PartiallyShipped,
        Self::InTransit,
        Self::PartiallyReceived,
        Self::Received,
        Self::Closed,
        Self::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PartiallyShipped => "partially_shipped",
            Self::InTransit => "in_transit",
            Self::PartiallyReceived => "partially_received",
            Self::Received => "received",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }

    pub fn can_ship(self) -> bool {
        matches!(
            self,
            Self::Draft | Self::PartiallyShipped | Self::PartiallyReceived
        )
    }

    pub fn can_receive(self) -> bool {
        matches!(
            self,
            Self::PartiallyShipped | Self::InTransit | Self::PartiallyReceived
        )
    }

    pub fn can_close(self) -> bool {
        matches!(
            self,
            Self::PartiallyShipped | Self::InTransit | Self::PartiallyReceived
        )
    }

    pub fn can_cancel(self) -> bool {
        matches!(self, Self::Draft)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Received | Self::Closed | Self::Cancelled)
    }
}

/// List reads include lines and empty shipments/receipts/events; single reads
/// and writes populate all nested collections.
#[derive(Clone, Debug)]
pub struct TransferOrder {
    pub id: i64,
    pub company_id: i64,
    pub transfer_number: i64,
    pub status: TransferStatus,
    pub source_location_code: String,
    pub destination_location_code: String,
    pub in_transit_location_code: Option<String>,
    pub expected_ship_on: Option<String>,
    pub expected_receive_on: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub close_reason: Option<String>,
    pub cancel_reason: Option<String>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub first_shipped_at: Option<SystemTime>,
    pub received_at: Option<SystemTime>,
    pub closed_by_user_id: Option<i64>,
    pub closed_by_impersonator_id: Option<i64>,
    pub closed_at: Option<SystemTime>,
    pub cancelled_by_user_id: Option<i64>,
    pub cancelled_by_impersonator_id: Option<i64>,
    pub cancelled_at: Option<SystemTime>,
    pub revision: i32,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub lines: Vec<TransferOrderLine>,
    pub shipments: Vec<TransferShipment>,
    pub receipts: Vec<TransferReceipt>,
    pub events: Vec<TransferEvent>,
}

#[derive(Clone, Debug)]
pub struct TransferOrderLine {
    pub id: i64,
    pub line_number: i32,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub ordered_quantity: Decimal,
    pub shipped_quantity: Decimal,
    pub received_quantity: Decimal,
    pub transit_variance_quantity: Decimal,
}

impl TransferOrderLine {
    pub fn unshipped_quantity(&self) -> Decimal {
        self.ordered_quantity - self.shipped_quantity
    }

    pub fn in_transit_quantity(&self) -> Decimal {
        self.shipped_quantity - self.received_quantity - self.transit_variance_quantity
    }
}

#[derive(Clone, Debug)]
pub struct TransferShipment {
    pub id: i64,
    pub shipment_number: i32,
    pub shipped_on: String,
    pub source_location_code: String,
    pub in_transit_location_code: String,
    pub carrier_reference: Option<String>,
    pub notes: Option<String>,
    pub shipped_by_user_id: i64,
    pub shipped_by_impersonator_id: Option<i64>,
    pub shipped_at: SystemTime,
    pub lines: Vec<TransferShipmentLine>,
}

#[derive(Clone, Debug)]
pub struct TransferShipmentLine {
    pub id: i64,
    pub line_number: i32,
    pub transfer_order_line_id: i64,
    pub order_line_number: i32,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub lot_code: Option<String>,
    pub shipped_quantity: Decimal,
    pub received_quantity: Decimal,
    pub transit_variance_quantity: Decimal,
}

impl TransferShipmentLine {
    pub fn in_transit_quantity(&self) -> Decimal {
        self.shipped_quantity - self.received_quantity - self.transit_variance_quantity
    }
}

#[derive(Clone, Debug)]
pub struct TransferReceipt {
    pub id: i64,
    pub receipt_number: i32,
    pub received_on: String,
    pub in_transit_location_code: String,
    pub destination_location_code: String,
    pub notes: Option<String>,
    pub received_by_user_id: i64,
    pub received_by_impersonator_id: Option<i64>,
    pub received_at: SystemTime,
    pub lines: Vec<TransferReceiptLine>,
}

#[derive(Clone, Debug)]
pub struct TransferReceiptLine {
    pub id: i64,
    pub line_number: i32,
    pub transfer_order_line_id: i64,
    pub order_line_number: i32,
    pub shipment_id: i64,
    pub shipment_number: i32,
    pub shipment_line_id: i64,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub lot_code: Option<String>,
    pub received_quantity: Decimal,
}

#[derive(Clone, Debug)]
pub struct TransferEvent {
    pub id: i64,
    pub from_status: Option<TransferStatus>,
    pub to_status: TransferStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

/// Active stock sitting in an in-transit location per shipment line and lot.
#[derive(Clone, Debug)]
pub struct InTransitLot {
    pub company_id: i64,
    pub transfer_order_id: i64,
    pub transfer_number: i64,
    pub order_status: TransferStatus,
    pub shipment_id: i64,
    pub shipment_number: i32,
    pub shipment_line_id: i64,
    pub transfer_order_line_id: i64,
    pub order_line_number: i32,
    pub shipped_on: String,
    pub source_location_code: String,
    pub in_transit_location_code: String,
    pub destination_location_code: String,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub lot_code: Option<String>,
    pub shipped_quantity: Decimal,
    pub received_quantity: Decimal,
    pub in_transit_quantity: Decimal,
}

#[derive(Clone, Debug, Default)]
pub struct NewTransferOrderLine {
    pub item_ref: String,
    pub description: String,
    pub unit: String,
    pub ordered_quantity: String,
}

#[derive(Clone, Debug, Default)]
pub struct NewTransferOrder {
    pub source_location_code: String,
    pub destination_location_code: String,
    pub in_transit_location_code: String,
    pub expected_ship_on: Option<String>,
    pub expected_receive_on: Option<String>,
    pub reference: String,
    pub notes: String,
    pub lines: Vec<NewTransferOrderLine>,
}

/// Omitted fields remain unchanged; blank optional texts clear them.
#[derive(Clone, Debug, Default)]
pub struct TransferOrderChanges {
    pub source_location_code: Option<String>,
    pub destination_location_code: Option<String>,
    pub in_transit_location_code: Option<String>,
    pub expected_ship_on: Option<String>,
    pub expected_receive_on: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub lines: Option<Vec<NewTransferOrderLine>>,
}

#[derive(Clone, Debug, Default)]
pub struct NewShipmentLine {
    pub transfer_order_line_id: i64,
    pub lot_code: String,
    pub quantity: String,
}

/// `shipped_on: None` defaults to today where the company is; `Some(blank)` is refused.
#[derive(Clone, Debug, Default)]
pub struct NewShipment {
    pub shipped_on: Option<String>,
    pub carrier_reference: String,
    pub notes: String,
    pub lines: Vec<NewShipmentLine>,
}

#[derive(Clone, Debug, Default)]
pub struct NewReceiptLine {
    pub shipment_line_id: i64,
    pub quantity: String,
}

/// `received_on: None` defaults to today where the company is; `Some(blank)` is refused.
#[derive(Clone, Debug, Default)]
pub struct NewReceipt {
    pub received_on: Option<String>,
    pub notes: String,
    pub lines: Vec<NewReceiptLine>,
}

#[derive(Clone, Copy, Debug)]
pub struct TransferOrderQuery {
    pub status: Option<TransferStatus>,
    pub limit: i64,
}

impl Default for TransferOrderQuery {
    fn default() -> Self {
        Self {
            status: None,
            limit: crate::DEFAULT_LIMIT,
        }
    }
}

#[derive(Clone, Debug)]
pub struct InTransitQuery {
    pub item_ref: Option<String>,
    pub lot_code: Option<String>,
    pub limit: i64,
}

impl Default for InTransitQuery {
    fn default() -> Self {
        Self {
            item_ref: None,
            lot_code: None,
            limit: crate::DEFAULT_LIMIT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    Saved(T),
    Refused(Refusal),
    CompanyArchived,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub field: &'static str,
    pub line: Option<usize>,
    pub message: String,
}

impl FieldError {
    pub(crate) fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            line: None,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Invalid(Vec<FieldError>),
    OrderNotFound,
    NoLines,
    InvalidTransition {
        status: &'static str,
        target: &'static str,
    },
    InTransitLocationRequired,
    NothingToShip,
    NothingToReceive,
    OverShipped {
        line_number: i32,
        remaining: Decimal,
    },
    OverReceived {
        shipment_line_id: i64,
        remaining: Decimal,
    },
    PickingListNotFound,
    PackingListNotFound,
    SalesOrderNotFound,
    SalesOrderNotOpen,
    NoPackages,
    NothingToPick,
    NothingToPack,
    OverPicked {
        line_number: i32,
        remaining: Decimal,
    },
    PickBalanceReduced {
        line_number: i32,
        remaining: Decimal,
        shipped: Option<Decimal>,
    },
    OverPacked {
        allocation_id: i64,
        remaining: Decimal,
    },
    OverAllocatedSalesOrder {
        line_number: i32,
        remaining: Decimal,
    },
    ActivePackingListExists,
    DeliveryDraftUnavailable,
    DeliveryDraftNotFound,
    DeliveryDraftAlreadyMatched {
        delivery_number: String,
    },
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Self::Invalid(errors) if errors.is_empty() => "Check the values entered.".into(),
            Self::Invalid(errors) => errors
                .iter()
                .map(|e| crate::validate::field_message(e.field, e.line, &e.message))
                .collect::<Vec<_>>()
                .join(" "),
            Self::OrderNotFound => "Transfer order was not found.".into(),
            Self::NoLines => "Add at least one line.".into(),
            Self::InvalidTransition { status, .. } => {
                format!("This action is unavailable while the record is {}.", status.replace('_', " "))
            }
            Self::InTransitLocationRequired => {
                "Set an in-transit location on the transfer order or in Warehouse settings before shipping.".into()
            }
            Self::NothingToShip => {
                "All ordered quantities on this transfer order have already been shipped.".into()
            }
            Self::NothingToReceive => {
                "No quantities remain in transit on this transfer order.".into()
            }
            Self::OverShipped { line_number, remaining } => format!(
                "Line {line_number} cannot ship more than the remaining unshipped quantity ({remaining})."
            ),
            Self::OverReceived { shipment_line_id, remaining } => format!(
                "Shipment line #{shipment_line_id} cannot receive more than the remaining in-transit quantity ({remaining})."
            ),
            Self::PickingListNotFound => "Picking list was not found.".into(),
            Self::PackingListNotFound => "Packing list was not found.".into(),
            Self::SalesOrderNotFound => "Confirmed sales order was not found.".into(),
            Self::SalesOrderNotOpen => {
                "Confirmed sales order has no open quantity remaining to pick.".into()
            }
            Self::NoPackages => "Add at least one package with packed lines.".into(),
            Self::NothingToPick => {
                "All requested quantities on this picking list have already been picked or closed short.".into()
            }
            Self::NothingToPack => {
                "No unpacked picked quantities remain on this picking list.".into()
            }
            Self::OverPicked { line_number, remaining } => format!(
                "Line {line_number} cannot pick or short-pick more than the remaining quantity ({remaining})."
            ),
            Self::PickBalanceReduced {
                line_number,
                remaining,
                shipped: Some(shipped),
            } => format!(
                "Line {line_number} can only pick {remaining}: {shipped} already shipped elsewhere. Clear the old pick entries and review before confirming."
            ),
            Self::PickBalanceReduced {
                line_number,
                remaining,
                shipped: None,
            } => format!(
                "Line {line_number} can only pick {remaining} because the open sales order balance changed. Clear the old pick entries and review before confirming."
            ),
            Self::OverPacked { allocation_id, remaining } => format!(
                "Pick allocation #{allocation_id} cannot pack more than the remaining unpacked quantity ({remaining})."
            ),
            Self::OverAllocatedSalesOrder { line_number, remaining } => format!(
                "Sales order line {line_number} cannot pick more than the remaining open quantity ({remaining})."
            ),
            Self::ActivePackingListExists => {
                "Cancel active packing lists for this picking list before cancelling it.".into()
            }
            Self::DeliveryDraftUnavailable => {
                "Delivery draft matching is unavailable right now. Clear the matched delivery draft to save.".into()
            }
            Self::DeliveryDraftNotFound => {
                "The matched delivery draft is no longer open for this sales order. Choose another draft or clear the match.".into()
            }
            Self::DeliveryDraftAlreadyMatched { delivery_number } => format!(
                "Delivery draft {delivery_number} is already matched to another active packing list."
            ),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text())
    }
}
