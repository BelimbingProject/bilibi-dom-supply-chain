//! Schema-free landed cost views and inputs, re-exported from `receiving`.
pub use bilibi_supply_chain_purchasing::AllocationMethod;
use rust_decimal::Decimal;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandedCostStatus {
    Draft,
    Posted,
    Cancelled,
}
impl LandedCostStatus {
    pub const ALL: [Self; 3] = [Self::Draft, Self::Posted, Self::Cancelled];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Posted => "posted",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandedCostKind {
    Allocation,
    Reversal,
}
impl LandedCostKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allocation => "allocation",
            Self::Reversal => "reversal",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LandedCost {
    pub id: i64,
    pub landed_cost_number: i64,
    pub kind: LandedCostKind,
    pub status: LandedCostStatus,
    pub reverses_landed_cost_id: Option<i64>,
    pub reason: Option<String>,
    pub effective_on: String,
    pub currency_code: String,
    /// The decimals its money is shown with.
    pub minor_units: u32,
    pub supplier_id: Option<i64>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub posted_by_user_id: Option<i64>,
    pub posted_by_impersonator_id: Option<i64>,
    pub posted_at: Option<SystemTime>,
    pub cancelled_at: Option<SystemTime>,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    pub reverses_landed_cost_number: Option<i64>,
    pub reversed_by_landed_cost_id: Option<i64>,
    pub reversed_by_landed_cost_number: Option<i64>,
    pub receipt_ids: Vec<i64>,
    pub charges: Vec<LandedCostCharge>,
    pub allocations: Vec<LandedCostAllocation>,
    pub events: Vec<LandedCostEvent>,
}
impl LandedCost {
    /// Total allocated amount in `self.currency_code` (once posted, or sum of
    /// charges already converted).
    pub fn total_allocated(&self) -> Decimal {
        self.charges
            .iter()
            .filter_map(|c| c.allocated_amount)
            .fold(Decimal::ZERO, |a, b| a.saturating_add(b))
    }
}

#[derive(Clone, Debug)]
pub struct LandedCostCharge {
    pub id: i64,
    pub line_number: i32,
    pub description: String,
    pub charge_type: Option<String>,
    pub supplier_id: Option<i64>,
    pub reference: Option<String>,
    pub currency_code: String,
    pub amount: Decimal,
    /// The decimals `amount` is shown with.
    pub minor_units: u32,
    pub allocation_method: AllocationMethod,
    pub exchange_rate: Option<Decimal>,
    pub rate_date: Option<String>,
    pub rate_path: Option<String>,
    pub allocated_amount: Option<Decimal>,
}

#[derive(Clone, Debug)]
pub struct LandedCostAllocation {
    pub id: i64,
    pub charge_id: i64,
    pub receipt_id: i64,
    pub receipt_line_id: i64,
    pub order_id: i64,
    pub order_line_id: i64,
    pub basis_value: Decimal,
    pub allocated_amount: Decimal,
    pub unit_cost_delta: Decimal,
}

#[derive(Clone, Debug)]
pub struct LandedCostEvent {
    pub id: i64,
    pub from_status: Option<LandedCostStatus>,
    pub to_status: LandedCostStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

/// Net posted landed cost allocated onto one receipt line across all active
/// (posted, unreversed) landed costs, grouped by allocation currency.
#[derive(Clone, Debug)]
pub struct ReceiptLineLandedSummary {
    pub receipt_line_id: i64,
    pub currency_code: String,
    /// The decimals `allocated_amount` is shown with.
    pub minor_units: u32,
    pub allocated_amount: Decimal,
    pub unit_cost_delta: Decimal,
}

#[derive(Clone, Debug, Default)]
pub struct NewLandedCostCharge {
    pub description: String,
    pub charge_type: String,
    pub supplier_id: Option<i64>,
    pub reference: String,
    pub currency_code: String,
    pub amount: String,
    pub allocation_method: String,
}

/// `effective_on: None` means today where the company is.
#[derive(Clone, Debug, Default)]
pub struct NewLandedCost {
    pub effective_on: Option<String>,
    pub currency_code: String,
    pub supplier_id: Option<i64>,
    pub reference: String,
    pub notes: String,
    pub receipt_ids: Vec<i64>,
    pub charges: Vec<NewLandedCostCharge>,
}

#[derive(Clone, Debug, Default)]
pub struct LandedCostReversal {
    pub reason: String,
    pub effective_on: Option<String>,
    pub notes: String,
}

#[derive(Clone, Copy, Debug)]
pub struct LandedCostQuery {
    pub status: Option<LandedCostStatus>,
    pub receipt_id: Option<i64>,
    pub limit: i64,
}
impl Default for LandedCostQuery {
    fn default() -> Self {
        Self {
            status: None,
            receipt_id: None,
            limit: 100,
        }
    }
}
