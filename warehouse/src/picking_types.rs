//! Schema-free views, inputs and query models for outbound picking and packing lists.
use rust_decimal::Decimal;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickingStatus {
    Draft,
    InProgress,
    Picked,
    Packed,
    Cancelled,
}

impl PickingStatus {
    pub const ALL: [Self; 5] = [
        Self::Draft,
        Self::InProgress,
        Self::Picked,
        Self::Packed,
        Self::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::InProgress => "in_progress",
            Self::Picked => "picked",
            Self::Packed => "packed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }

    pub fn can_pick(self) -> bool {
        matches!(self, Self::Draft | Self::InProgress)
    }

    pub fn can_pack(self) -> bool {
        matches!(self, Self::InProgress | Self::Picked)
    }

    pub fn can_cancel(self) -> bool {
        matches!(self, Self::Draft | Self::InProgress | Self::Picked)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Packed | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackingStatus {
    Draft,
    Packed,
    Cancelled,
}

impl PackingStatus {
    pub const ALL: [Self; 3] = [Self::Draft, Self::Packed, Self::Cancelled];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Packed => "packed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }

    pub fn can_edit(self) -> bool {
        matches!(self, Self::Draft)
    }

    pub fn can_complete(self) -> bool {
        matches!(self, Self::Draft)
    }

    pub fn can_cancel(self) -> bool {
        matches!(self, Self::Draft)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Packed | Self::Cancelled)
    }
}

#[derive(Clone, Debug)]
pub struct ConfirmedSalesOrder {
    pub id: i64,
    pub company_id: i64,
    pub sales_order_id: i64,
    pub sales_order_number: String,
    pub sales_order_revision: i32,
    pub status: String,
    pub customer_kind: Option<String>,
    pub customer_id: Option<i64>,
    pub customer_code: Option<String>,
    pub part_count: i32,
    pub parts_received: i32,
    pub confirmed_at: SystemTime,
    pub cancelled_at: Option<SystemTime>,
    pub lines: Vec<ConfirmedSalesOrderLine>,
}

#[derive(Clone, Debug)]
pub struct ConfirmedSalesOrderLine {
    pub id: i64,
    pub line_number: i32,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub ordered_quantity: Decimal,
    pub allocated_quantity: Decimal,
    /// Dispatched outside this line’s active picking allocations.
    pub shipped_elsewhere: Decimal,
}

impl ConfirmedSalesOrderLine {
    pub(crate) fn balance(&self) -> Decimal {
        self.ordered_quantity - self.allocated_quantity - self.shipped_elsewhere
    }

    pub fn open_quantity(&self) -> Decimal {
        self.balance().max(Decimal::ZERO)
    }
}

#[derive(Clone, Debug)]
pub struct PickingList {
    pub id: i64,
    pub company_id: i64,
    pub picking_number: i64,
    pub status: PickingStatus,
    pub warehouse_location_code: String,
    pub sales_order_id: Option<i64>,
    pub sales_order_number: Option<String>,
    pub customer_kind: Option<String>,
    pub customer_id: Option<i64>,
    pub customer_code: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub cancel_reason: Option<String>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub picked_at: Option<SystemTime>,
    pub packed_at: Option<SystemTime>,
    pub cancelled_by_user_id: Option<i64>,
    pub cancelled_by_impersonator_id: Option<i64>,
    pub cancelled_at: Option<SystemTime>,
    pub revision: i32,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub lines: Vec<PickingListLine>,
    pub allocations: Vec<PickingAllocation>,
    pub events: Vec<PickingEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickCap {
    AlreadyShipped(Decimal),
    SalesOrderCancelled,
    SalesOrderNotConfirmed,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShippedProvenance {
    pub(crate) delivery_id: Option<i64>,
    pub(crate) delivery_number: Option<String>,
    pub(crate) shipped_at: Option<String>,
    pub(crate) quantity: Decimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickLimit {
    pub(crate) pickable: Decimal,
    pub(crate) cap: Option<PickCap>,
    pub(crate) shipments: Vec<ShippedProvenance>,
}

#[derive(Clone, Debug)]
pub struct PickingListLine {
    pub id: i64,
    pub line_number: i32,
    pub source_order_line_number: Option<i32>,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub bin_code: Option<String>,
    pub pick_sequence: i32,
    pub requested_quantity: Decimal,
    pub picked_quantity: Decimal,
    pub short_quantity: Decimal,
    pub short_reason: Option<String>,
    pub(crate) pick_limit: Option<PickLimit>,
}

impl PickingListLine {
    /// Quantity still pickable on this line (capped by unshipped sales order
    /// balance when linked).
    pub fn remaining_quantity(&self) -> Decimal {
        self.pick_limit
            .as_ref()
            .map_or_else(|| self.outstanding(), |limit| limit.pickable)
    }

    pub(crate) fn pick_cap(&self) -> Option<PickCap> {
        self.pick_limit.as_ref().and_then(|limit| limit.cap)
    }

    pub(crate) fn shipped_provenance(&self) -> &[ShippedProvenance] {
        self.pick_limit
            .as_ref()
            .map_or(&[], |limit| limit.shipments.as_slice())
    }

    pub(crate) fn outstanding(&self) -> Decimal {
        self.requested_quantity - self.picked_quantity - self.short_quantity
    }
}

#[derive(Clone, Debug)]
pub struct PickingAllocation {
    pub id: i64,
    pub picking_list_line_id: i64,
    pub order_line_number: i32,
    pub pick_number: i32,
    pub line_number: i32,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub lot_code: Option<String>,
    pub picked_quantity: Decimal,
    pub packed_quantity: Decimal,
    pub picked_by_user_id: i64,
    pub picked_by_impersonator_id: Option<i64>,
    pub picked_at: SystemTime,
}

impl PickingAllocation {
    pub fn unpacked_quantity(&self) -> Decimal {
        self.picked_quantity - self.packed_quantity
    }
}

#[derive(Clone, Debug)]
pub struct PickingEvent {
    pub id: i64,
    pub from_status: Option<PickingStatus>,
    pub to_status: PickingStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

#[derive(Clone, Debug)]
pub struct PackingList {
    pub id: i64,
    pub company_id: i64,
    pub packing_number: i64,
    pub picking_list_id: i64,
    pub picking_number: i64,
    pub status: PackingStatus,
    pub warehouse_location_code: String,
    pub sales_order_id: Option<i64>,
    pub sales_order_number: Option<String>,
    pub customer_kind: Option<String>,
    pub customer_id: Option<i64>,
    pub customer_code: Option<String>,
    pub ship_to: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub matched_delivery_id: Option<i64>,
    pub matched_delivery_number: Option<String>,
    pub cancel_reason: Option<String>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub packed_by_user_id: Option<i64>,
    pub packed_by_impersonator_id: Option<i64>,
    pub packed_at: Option<SystemTime>,
    pub cancelled_by_user_id: Option<i64>,
    pub cancelled_by_impersonator_id: Option<i64>,
    pub cancelled_at: Option<SystemTime>,
    pub revision: i32,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub packages: Vec<PackingPackage>,
    pub events: Vec<PackingEvent>,
}

#[derive(Clone, Debug)]
pub struct PackingPackage {
    pub id: i64,
    pub package_number: i32,
    pub package_type: String,
    pub gross_weight: Option<Decimal>,
    pub net_weight: Option<Decimal>,
    pub weight_unit: Option<String>,
    pub length: Option<Decimal>,
    pub width: Option<Decimal>,
    pub height: Option<Decimal>,
    pub dimension_unit: Option<String>,
    pub notes: Option<String>,
    pub lines: Vec<PackingPackageLine>,
}

#[derive(Clone, Debug)]
pub struct PackingPackageLine {
    pub id: i64,
    pub line_number: i32,
    pub picking_list_line_id: i64,
    pub picking_allocation_id: i64,
    pub source_order_line_number: Option<i32>,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub lot_code: Option<String>,
    pub quantity: Decimal,
}

#[derive(Clone, Debug)]
pub struct PackingEvent {
    pub id: i64,
    pub from_status: Option<PackingStatus>,
    pub to_status: PackingStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

// --- Write Inputs ---

#[derive(Clone, Debug, Default)]
pub struct NewPickingListLine {
    pub source_order_line_number: Option<i32>,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: String,
    pub unit: String,
    pub bin_code: String,
    pub pick_sequence: Option<i32>,
    pub requested_quantity: String,
}

#[derive(Clone, Debug, Default)]
pub struct NewPickingList {
    pub warehouse_location_code: String,
    pub sales_order_id: Option<i64>,
    pub sales_order_number: String,
    pub customer_kind: String,
    pub customer_id: Option<i64>,
    pub customer_code: String,
    pub reference: String,
    pub notes: String,
    pub lines: Vec<NewPickingListLine>,
}

#[derive(Clone, Debug, Default)]
pub struct PickingListChanges {
    pub warehouse_location_code: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub lines: Option<Vec<NewPickingListLine>>,
}

#[derive(Clone, Debug, Default)]
pub struct NewPickAllocation {
    pub picking_list_line_id: i64,
    pub lot_code: String,
    pub quantity: String,
}

#[derive(Clone, Debug, Default)]
pub struct ShortPickInput {
    pub picking_list_line_id: i64,
    pub short_quantity: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct ConfirmPickInput {
    pub allocations: Vec<NewPickAllocation>,
    pub short_picks: Vec<ShortPickInput>,
}

#[derive(Clone, Debug, Default)]
pub struct NewPackingPackageLine {
    pub picking_allocation_id: i64,
    pub quantity: String,
}

#[derive(Clone, Debug, Default)]
pub struct NewPackingPackage {
    pub package_type: String,
    pub gross_weight: String,
    pub net_weight: String,
    pub weight_unit: String,
    pub length: String,
    pub width: String,
    pub height: String,
    pub dimension_unit: String,
    pub notes: String,
    pub lines: Vec<NewPackingPackageLine>,
}

#[derive(Clone, Debug, Default)]
pub struct NewPackingList {
    pub picking_list_id: i64,
    pub ship_to: String,
    pub reference: String,
    pub notes: String,
    pub matched_delivery_id: Option<i64>,
    pub packages: Vec<NewPackingPackage>,
}

#[derive(Clone, Debug, Default)]
pub struct PackingListChanges {
    pub ship_to: Option<String>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    /// `None` leaves the matched delivery unchanged; `Some(None)` clears it;
    /// `Some(Some(id))` binds to that open delivery draft.
    pub matched_delivery_id: Option<Option<i64>>,
    pub packages: Option<Vec<NewPackingPackage>>,
}

#[derive(Clone, Copy, Debug)]
pub struct PickingListQuery {
    pub status: Option<PickingStatus>,
    pub limit: i64,
}

impl Default for PickingListQuery {
    fn default() -> Self {
        Self {
            status: None,
            limit: crate::DEFAULT_LIMIT,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PackingListQuery {
    pub status: Option<PackingStatus>,
    pub picking_list_id: Option<i64>,
    pub limit: i64,
}

impl Default for PackingListQuery {
    fn default() -> Self {
        Self {
            status: None,
            picking_list_id: None,
            limit: crate::DEFAULT_LIMIT,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SalesOrderQuery {
    pub open_only: bool,
    pub limit: i64,
}

impl Default for SalesOrderQuery {
    fn default() -> Self {
        Self {
            open_only: true,
            limit: crate::DEFAULT_LIMIT,
        }
    }
}
