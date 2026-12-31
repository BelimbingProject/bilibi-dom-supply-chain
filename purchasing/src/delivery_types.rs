//! The delivery portal's record types: forwarders, delivery notices (advance
//! shipping notices) and freight bills. The facade re-exports them; the
//! schema and SQL stay in `delivery`.
use rust_decimal::Decimal;
use std::time::SystemTime;

/// An open order and the quantity still available for a new notice on each current line.
#[derive(Clone, Debug)]
pub struct SupplierOrder {
    pub(crate) form_lines: std::collections::HashMap<i64, i64>,
    pub order: crate::Order,
    pub balances: std::collections::HashMap<i64, NoticeBalance>,
}

/// The part of an order line already announced and the part still available.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoticeBalance {
    pub announced: Decimal,
    pub available: Decimal,
}

/// A party the company ships through. Like a supplier it is deactivated,
/// never deleted, and its code is fixed for good.
#[derive(Clone, Debug)]
pub struct Forwarder {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub contact_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub active: bool,
    pub party_kind: Option<String>,
    pub party_id: Option<i64>,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
}

/// A forwarder as a form submits it; texts are trimmed and a blank optional
/// text is stored as absent.
#[derive(Clone, Debug)]
pub struct NewForwarder {
    pub code: String,
    pub name: String,
    pub contact_name: String,
    pub email: String,
    pub phone: String,
    pub active: bool,
}
impl Default for NewForwarder {
    fn default() -> Self {
        Self {
            code: String::new(),
            name: String::new(),
            contact_name: String::new(),
            email: String::new(),
            phone: String::new(),
            active: true,
        }
    }
}

/// A change to a forwarder: only the fields given change, and its code never
/// does. A blank optional text clears it.
#[derive(Clone, Debug, Default)]
pub struct ForwarderChanges {
    pub name: Option<String>,
    pub contact_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub active: Option<bool>,
    /// The `active` the caller last saw. When the record has left it, the
    /// write is refused and nothing changes; `None` asks for no such check.
    pub expected_active: Option<bool>,
}

/// The statuses a delivery notice moves through. The supplier owns it until
/// it submits; staff then accept or reject it, and it becomes received when
/// a receipt that names it leaves nothing still to come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryStatus {
    Draft,
    Submitted,
    Accepted,
    Rejected,
    Cancelled,
    Received,
}
impl DeliveryStatus {
    pub const ALL: [Self; 6] = [
        Self::Draft,
        Self::Submitted,
        Self::Accepted,
        Self::Rejected,
        Self::Cancelled,
        Self::Received,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Cancelled => "cancelled",
            Self::Received => "received",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
    /// Goods may be received against the notice: it is submitted or accepted.
    pub fn awaits_goods(self) -> bool {
        matches!(self, Self::Submitted | Self::Accepted)
    }
}

/// The statuses a freight bill moves through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreightStatus {
    Draft,
    Submitted,
    Accepted,
    Rejected,
}
impl FreightStatus {
    pub const ALL: [Self; 4] = [Self::Draft, Self::Submitted, Self::Accepted, Self::Rejected];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// One line of a delivery notice. A draft can point to the current version of
/// its order line. After submission, the line ID stays as recorded.
#[derive(Clone, Debug)]
pub struct DeliveryLine {
    pub(crate) form_line_id: i64,
    /// The order's current line this one follows, when the order still has it.
    pub(crate) current_line_id: Option<i64>,
    pub id: i64,
    pub order_line_id: i64,
    pub line_number: i32,
    pub description: String,
    /// The company's own reference of the item, when the order line has one.
    pub item_ref: Option<String>,
    pub unit: String,
    /// Forwarder portal reads mask `ordered`, `received`, `noticed_elsewhere`
    /// and `open` with zero.
    pub ordered: Decimal,
    pub received: Decimal,
    pub noticed_elsewhere: Decimal,
    pub open: Decimal,
    pub quantity: Decimal,
    /// Received on receipts that name this notice.
    pub arrived: Decimal,
    pub(crate) room: Decimal,
}
impl DeliveryLine {
    /// What the notice announced and has not arrived yet, never below zero.
    /// Capped at what the order line can still take, except on forwarder
    /// reads and, for the supplier, while the order is not sent. Zero on a
    /// received, rejected or cancelled notice and on a closed or cancelled
    /// order.
    pub fn to_come(&self) -> Decimal {
        to_come(self.quantity, self.arrived, self.room)
    }
}

/// One append-only history row of a delivery notice.
#[derive(Clone, Debug)]
pub struct DeliveryEvent {
    pub id: i64,
    pub from_status: Option<DeliveryStatus>,
    pub to_status: DeliveryStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

/// A supplier's advance shipping notice for one purchase order, its lines,
/// history and the freight bills raised against it.
#[derive(Clone, Debug)]
pub struct DeliveryNotice {
    pub id: i64,
    pub company_id: i64,
    pub notice_number: i64,
    pub order_id: i64,
    pub order_number: i64,
    pub supplier_id: i64,
    pub supplier_code: String,
    pub supplier_name: String,
    pub forwarder_id: Option<i64>,
    pub forwarder_code: Option<String>,
    pub forwarder_name: Option<String>,
    pub status: DeliveryStatus,
    /// The supplier's delivery order number, required to submit.
    pub reference: Option<String>,
    /// An ISO date (`YYYY-MM-DD`).
    pub expected_on: Option<String>,
    pub notes: Option<String>,
    pub(crate) order_open: bool,
    /// Private Base Media attachment public IDs by document kind; access is
    /// checked by Base Media on every download.
    pub(crate) documents: std::collections::BTreeMap<DeliveryDocumentKind, String>,
    pub version: i64,
    pub submitted_at: Option<SystemTime>,
    pub decided_at: Option<SystemTime>,
    pub decision_reason: Option<String>,
    pub decided_by_user_id: Option<i64>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    pub lines: Vec<DeliveryLine>,
    pub events: Vec<DeliveryEvent>,
    pub bills: Vec<FreightBill>,
}

/// One line a supplier notices, as text typed into the form.
#[derive(Clone, Debug, Default)]
pub struct NewDeliveryLine {
    pub order_line_id: i64,
    pub quantity: String,
}

/// A new delivery notice for one open purchase order.
#[derive(Clone, Debug, Default)]
pub struct NewDeliveryNotice {
    pub order_id: i64,
    pub reference: String,
    pub expected_on: String,
    pub notes: String,
    pub lines: Vec<NewDeliveryLine>,
}

/// A change to a draft delivery notice; only the fields given change, and
/// `lines`, when given, replaces every line.
#[derive(Clone, Debug, Default)]
pub struct DeliveryChanges {
    /// The version read by the caller. Required when submitting edits. Any
    /// supplied version must match the current record on save or submit.
    pub expected_version: Option<i64>,
    pub reference: Option<String>,
    pub expected_on: Option<String>,
    pub notes: Option<String>,
    pub lines: Option<Vec<NewDeliveryLine>>,
}

/// One append-only history row of a freight bill.
#[derive(Clone, Debug)]
pub struct FreightEvent {
    pub id: i64,
    pub from_status: Option<FreightStatus>,
    pub to_status: FreightStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

/// A forwarder's charge for one assigned delivery notice.
#[derive(Clone, Debug)]
pub struct FreightBill {
    pub id: i64,
    pub company_id: i64,
    pub bill_number: i64,
    pub notice_id: i64,
    pub notice_number: i64,
    pub forwarder_id: i64,
    pub forwarder_code: String,
    pub currency_code: String,
    pub amount: Decimal,
    /// The decimals `amount` is shown with.
    pub minor_units: u32,
    pub status: FreightStatus,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub version: i64,
    pub submitted_at: Option<SystemTime>,
    pub decided_at: Option<SystemTime>,
    pub decision_reason: Option<String>,
    pub decided_by_user_id: Option<i64>,
    pub created_by_user_id: i64,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    pub events: Vec<FreightEvent>,
}

/// A new freight bill against one assigned notice; `amount` is the text typed.
#[derive(Clone, Debug, Default)]
pub struct NewFreightBill {
    pub notice_id: i64,
    pub currency_code: String,
    pub amount: String,
    pub reference: String,
    pub notes: String,
}

/// A change to an undecided freight bill; only the fields given change.
#[derive(Clone, Debug, Default)]
pub struct FreightChanges {
    /// The version read by the caller, with the same rules as
    /// [`DeliveryChanges::expected_version`].
    pub expected_version: Option<i64>,
    pub currency_code: Option<String>,
    pub amount: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
}

/// The four document slots on a delivery notice.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryDocumentKind {
    DeliveryNote,
    PackingList,
    ShippingDocument,
    CertificateOfAnalysis,
}

impl DeliveryDocumentKind {
    pub const ALL: [Self; 4] = [
        Self::DeliveryNote,
        Self::PackingList,
        Self::ShippingDocument,
        Self::CertificateOfAnalysis,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeliveryNote => "delivery_note",
            Self::PackingList => "packing_list",
            Self::ShippingDocument => "shipping_document",
            Self::CertificateOfAnalysis => "certificate_of_analysis",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::DeliveryNote => "Delivery note",
            Self::PackingList => "Packing list",
            Self::ShippingDocument => "Shipping document",
            Self::CertificateOfAnalysis => "Certificate of analysis",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl DeliveryNotice {
    /// The receiving team may open this notice's papers: while it awaits
    /// goods or is received, never a draft, rejected or cancelled notice.
    pub fn papers_for_receiving(&self) -> bool {
        self.status.awaits_goods() || self.status == DeliveryStatus::Received
    }
    pub fn has_document(&self, kind: DeliveryDocumentKind) -> bool {
        self.documents.contains_key(&kind)
    }
    /// A document may still be added: any slot on a draft, and an empty slot
    /// until every item on the notice has arrived (a part arrival does not
    /// close it).
    pub fn takes_document(&self, kind: DeliveryDocumentKind) -> bool {
        self.status == DeliveryStatus::Draft
            || (self.status.awaits_goods() && !self.has_document(kind))
    }
}

/// A notice as Receiving reads it before saving or posting a receipt that
/// names it: enough to check the order and to start the form.
#[derive(Clone, Debug)]
pub struct NoticeForReceipt {
    pub id: i64,
    pub notice_number: i64,
    pub order_id: i64,
    pub status: DeliveryStatus,
    /// The supplier's delivery order number.
    pub reference: Option<String>,
    pub lines: Vec<NoticeLineForReceipt>,
}

/// One notice line by the order's current line, with what is still to come.
#[derive(Clone, Debug)]
pub struct NoticeLineForReceipt {
    /// The order's current line this notice line follows.
    pub order_line_id: i64,
    pub quantity: Decimal,
    pub arrived: Decimal,
    pub(crate) room: Decimal,
}
impl NoticeLineForReceipt {
    pub fn to_come(&self) -> Decimal {
        to_come(self.quantity, self.arrived, self.room)
    }
}

pub(crate) fn to_come(quantity: Decimal, arrived: Decimal, room: Decimal) -> Decimal {
    (quantity - arrived).max(Decimal::ZERO).min(room)
}
