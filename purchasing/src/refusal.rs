//! Why a write was refused (Bilimbi's `{:error, reason}` short of
//! authorization): every case a page names to the reader.
use crate::{validate, vendor_rights, FieldError};

/// Why a write was refused (Bilimbi's `{:error, reason}` short of
/// authorization): every case a page names to the reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The input broke a rule; one message per field (an invalid changeset).
    Invalid(Vec<FieldError>),
    SupplierNotFound,
    /// The record already left the `active` state the caller last saw; the
    /// sentence names the state it has now.
    AlreadySet(String),
    /// The order names a supplier that has been deactivated.
    SupplierInactive,
    SupplierEmail,
    MailUnavailable,
    /// An email of the order is queued or on its way to the supplier.
    EmailPending,
    /// The order's amounts are too large to add up exactly.
    EmailTotals,
    TaxCodeNotFound,
    RequestNotFound,
    OrderNotFound,
    /// Goods are received against the order, so it is not cancelled.
    GoodsReceived,
    /// The record is in `status`, from which the action toward `target`
    /// does not apply (`{:invalid_transition, status, target}`).
    InvalidTransition {
        status: &'static str,
        target: &'static str,
    },
    /// Submission needs at least one line.
    NoLines,
    /// The previewed details or company approval rule changed since review.
    RuleChanged,
    /// A pre-upgrade submitted order needs a published approval rule or cancellation.
    ApprovalRuleRequired,
    /// The opening reference is on this order number, with other details.
    OpeningReferenceUsed(i64),
    /// An opening order finished before the company started here.
    OpeningOrder,
    ReturnNotFound,
    /// The delivery notice is not in this company, or not in the caller's reach.
    DeliveryNotFound,
    StaleDraft,
    /// Goods are received against the notice, so it is not rejected.
    NoticeGoodsReceived,
    /// A selected delivery document failed its security check and must be
    /// replaced before submitting.
    DeliveryDocumentQuarantined,
    /// The freight bill is not in this company, or not in the caller's reach.
    FreightBillNotFound,
    ForwarderNotFound,
    /// The forwarder has been deactivated.
    ForwarderInactive,
    /// The purchase request is awaiting a Workflow approval round.
    ManagedByWorkflow,
    /// A contributed submit guard refused the purchase request with this message.
    SubmitRefused(String),
    /// Adding or linking a vendor company needs Core's vendor rights, which the
    /// built-in Supply chain role holds.
    NeedsSupplyChain(vendor_rights::Adding),
}

impl Refusal {
    /// A page drawn before someone else's change asked for the state the
    /// record (`"Supplier"`, with its code) already has.
    pub(crate) fn already(record: &str, code: &str, active: bool) -> Self {
        let state = if active { "active" } else { "inactive" };
        Self::AlreadySet(format!("{record} {code} is already {state}."))
    }

    /// The reader-facing sentence for this refusal.
    pub fn text(&self) -> String {
        match self {
            Self::Invalid(errors) if errors.is_empty() => "Check the values entered.".into(),
            Self::Invalid(errors) => errors
                .iter()
                .map(|e| validate::field_message(e.field, e.line, &e.message))
                .collect::<Vec<_>>()
                .join(" "),
            Self::SupplierNotFound => "That supplier is no longer available.".into(),
            Self::AlreadySet(sentence) => sentence.clone(),
            Self::MailUnavailable => "Ask your administrator to set up outgoing email.".into(),
            Self::SupplierEmail => "Add a valid supplier email on the purchase order.".into(),
            Self::EmailPending => {
                "An order is being emailed to this supplier. Try again in a moment.".into()
            }
            Self::EmailTotals => "Amend the order with smaller amounts to email it.".into(),
            Self::SupplierInactive => "Choose an active supplier.".into(),
            Self::TaxCodeNotFound => "That tax code is no longer available.".into(),
            Self::RequestNotFound => "That purchase request is no longer available.".into(),
            Self::OrderNotFound => "That purchase order is no longer available.".into(),
            Self::GoodsReceived => {
                "Goods are received against this order. Reverse the receipts, or close it instead."
                    .into()
            }
            Self::InvalidTransition { status, .. } => format!(
                "This record is {}, so that action no longer applies.",
                status.replace('_', " ")
            ),
            Self::NoLines => "Add at least one line first.".into(),
            Self::RuleChanged => "Review the details and approval rule again.".into(),
            Self::ApprovalRuleRequired => {
                "Publish a purchase order approval rule or cancel the order.".into()
            }
            Self::OpeningReferenceUsed(number) => format!(
                "Purchase order #{number} already uses this reference with different details."
            ),
            Self::OpeningOrder => {
                "This is an opening order. It cannot be amended or returned.".into()
            }
            Self::ReturnNotFound => "That purchase return is no longer available.".into(),
            Self::StaleDraft => "This record changed since you opened it. Review the latest values before saving or submitting.".into(),
            Self::DeliveryNotFound => "That delivery notice is no longer available.".into(),
            Self::NoticeGoodsReceived => {
                "Goods are received against this delivery notice. Reverse the receipts to reject it."
                    .into()
            }
            Self::DeliveryDocumentQuarantined => {
                "Replace the PDF that failed the security check before submitting.".into()
            }
            Self::FreightBillNotFound => "That freight bill is no longer available.".into(),
            Self::ForwarderNotFound => "That forwarder is no longer available.".into(),
            Self::ForwarderInactive => "Choose an active forwarder.".into(),
            Self::ManagedByWorkflow => {
                "Open Approvals to decide or recall this submission.".into()
            }
            Self::SubmitRefused(message) => message.clone(),
            Self::NeedsSupplyChain(adding) => adding.sentence(),
        }
    }
}
