//! Purchasing (`supply_chain/purchasing`). The module contract, including
//! price agreements, purchase returns and custom fields, is `README.md`.
//!
//! This is the module's one facade. Other modules read and write through
//! [`Purchasing`], resolved from the registry as [`SERVICE`]; the schema, SQL
//! and validation stay private. Every call takes the sealed
//! [`Scope`] it was handed and an explicit company ID. Reads authorize
//! [`VIEW`] and writes their own capability for the scope's actor and the
//! target company at the moment they run, through
//! `bilibi_company::authorize_work_target`. A current company is not
//! required. The role reaches the tenant's operating companies; a trading
//! partner is refused by that check. A missing grant is `Error::Forbidden`.
//! Company 0 and a company that is not live in the tenant are `Error::NotFound`. A write
//! then holds the
//! company's writable lock inside its audited mutation transaction, so an
//! archived company is [`Outcome::CompanyArchived`] and one company's
//! purchasing writes run one at a time. See `README.md`.
mod agent_contracts;
mod agent_operations;
mod browse;
mod contributions;
mod custom;
mod delivery;
mod delivery_portal;
mod delivery_types;
mod delivery_writes;
mod follow_up;
mod forwarders;
mod freight;
mod money;
mod opening_orders;
mod order_changes;
mod order_events;
mod order_lifecycle;
mod order_types;
mod orders;
mod party_sync;
mod port;
mod prices;
mod request_approval;
mod request_guard;
mod requests;
mod returns;
mod suppliers;
mod tax_codes;
mod validate;
mod web;

pub(crate) use browse::prove_companies;
pub use browse::{browse_bounds, ListBrowse, ListPage, ReceivableOrder};
pub use contributions::{
    APPROVE_ORDERS, APPROVE_REQUESTS, CAPABILITIES, CONFIGURE, MANAGE_ORDERS, MANAGE_REQUESTS,
    RECEIVE_ORDERS, RECORD_OPENING_ORDERS, VIEW,
};
pub use delivery_types::{
    DeliveryChanges, DeliveryEvent, DeliveryLine, DeliveryNotice, DeliveryQuery, DeliveryStatus,
    Forwarder, ForwarderChanges, FreightBill, FreightChanges, FreightEvent, FreightStatus,
    NewDeliveryLine, NewDeliveryNotice, NewForwarder, NewFreightBill,
};
pub use order_types::{
    AllocationMethod, Amendment, NewOpeningOrder, NewOrder, NewOrderCharge, NewOrderLine,
    OpeningOrder, Order, OrderAmendment, OrderChanges, OrderCharge, OrderEvent, OrderFromRequest,
    OrderLine, OrderLineFacts, OrderLineReceived, OrderQuery, OrderReceiptState, OrderStatus,
    ReceiptLine,
};
pub use prices::{NewPriceAgreement, PriceAgreement, PriceAgreementChanges, PriceQuote};
pub use request_approval::{
    default_request_approval_rules, CASE as REQUEST_APPROVAL_CASE,
    DECIDE as REQUEST_APPROVAL_DECIDE, DECIDE_CONTRACT as REQUEST_APPROVAL_DECIDE_CONTRACT,
    POLICY_CONTRACT as REQUEST_APPROVAL_POLICY_CONTRACT,
    RECALL_CONTRACT as REQUEST_APPROVAL_RECALL_CONTRACT,
};
pub use request_guard::{RequestSubmitGuard, SubmitGuardFuture, REQUEST_SUBMIT_GUARDS};
pub use returns::{
    GoodsReturn, GoodsReturnLine, NewGoodsReturn, ReturnLineInput, ReturnQuery, ReturnStatus,
};

use bilibi_company::WriteError;
use bilibi_database::{Db, Error, MutationBoundary, MutationTransaction, Result};
use bilibi_events::Events;
pub use bilibi_tenancy::PortalScope;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use std::{sync::Arc, time::SystemTime};
use tokio_postgres::{Client, GenericClient};

/// The module ID, Bilimbi's, kept because IDs are persisted data.
pub const MODULE: &str = "supply_chain/purchasing";
/// The registry service ID of the [`Purchasing`] facade.
pub const SERVICE: &str = "supply_chain/purchasing.purchasing";

/// One refusal of a submitted value, in the words a form shows beside the
/// field. `line` is the 1-based line of a request's lines the field belongs
/// to, or `None` for a header field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub field: &'static str,
    pub line: Option<usize>,
    pub message: String,
}
impl FieldError {
    pub fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            line: None,
            message: message.into(),
        }
    }
}

/// Why a write was refused (Bilimbi's `{:error, reason}` short of
/// authorization): every case a page names to the reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The input broke a rule; one message per field (an invalid changeset).
    Invalid(Vec<FieldError>),
    SupplierNotFound,
    /// The order names a supplier that has been deactivated.
    SupplierInactive,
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
    /// The approver or rejecter is the person who submitted the request.
    OwnRequest,
    /// The approver is the person who submitted (or amended) the order.
    OwnOrder,
    /// The opening reference is on this order number, with other details.
    OpeningReferenceUsed(i64),
    /// An opening order finished before the company started here.
    OpeningOrder,
    /// The poster is the person who submitted the return.
    OwnReturn,
    ReturnNotFound,
    /// The delivery notice is not in this company, or not in the caller's reach.
    DeliveryNotFound,
    /// The freight bill is not in this company, or not in the caller's reach.
    FreightBillNotFound,
    ForwarderNotFound,
    /// The forwarder has been deactivated.
    ForwarderInactive,
    /// The purchase request is awaiting a Workflow approval round.
    ManagedByWorkflow,
    /// A contributed submit guard refused the purchase request with this message.
    SubmitRefused(String),
}
impl Refusal {
    /// The reader-facing sentence, as Bilimbi's `Web.Refusals.text/1` words it.
    pub fn text(&self) -> String {
        match self {
            Self::Invalid(errors) if errors.is_empty() => "Check the values entered.".into(),
            Self::Invalid(errors) => errors
                .iter()
                .map(validate::format_field_error)
                .collect::<Vec<_>>()
                .join(" "),
            Self::SupplierNotFound => "That supplier is no longer available.".into(),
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
            Self::OwnRequest => "You submitted this request, so someone else decides it.".into(),
            Self::OwnOrder => "You submitted this order, so someone else approves it.".into(),
            Self::OpeningReferenceUsed(number) => format!(
                "Purchase order #{number} already uses this reference with different details."
            ),
            Self::OpeningOrder => "This is an opening order. It cannot be amended or returned.".into(),
            Self::OwnReturn => "You submitted this return, so someone else posts it.".into(),
            Self::ReturnNotFound => "That purchase return is no longer available.".into(),
            Self::DeliveryNotFound => "That delivery notice is no longer available.".into(),
            Self::FreightBillNotFound => "That freight bill is no longer available.".into(),
            Self::ForwarderNotFound => "That forwarder is no longer available.".into(),
            Self::ForwarderInactive => "Choose an active forwarder.".into(),
            Self::ManagedByWorkflow => {
                "This purchase request is in workflow approval. Decide or recall it through Approvals."
                    .into()
            }
            Self::SubmitRefused(message) => message.clone(),
        }
    }
}

/// How a write ended. A refusal is an outcome a page names, never an `Error`.
#[derive(Debug)]
pub enum Outcome<T> {
    Saved(T),
    /// The write broke a rule or no longer applies; nothing changed.
    Refused(Refusal),
    /// The company is archived and read-only (Bilimbi `{:error, :company_archived}`).
    CompanyArchived,
}

/// A party the company buys from: a code unique in the company and fixed for
/// good, a name, and optional contact and address facts. Deactivated, never
/// deleted.
#[derive(Clone, Debug)]
pub struct Supplier {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub contact_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address_line1: Option<String>,
    pub address_line2: Option<String>,
    pub address_line3: Option<String>,
    pub locality: Option<String>,
    pub postcode: Option<String>,
    pub country_iso: Option<String>,
    pub admin1_code: Option<String>,
    /// Core party this supplier is, when the row was linked. `company` or `person`.
    pub party_kind: Option<String>,
    pub party_id: Option<i64>,
    pub active: bool,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    /// Operating company that owns this supplier. Never 0.
    pub company_id: i64,
}

/// A supplier as a form submits it: texts are trimmed, and a blank optional
/// text is stored as absent. `active` defaults to true, as the schema does.
#[derive(Clone, Debug)]
pub struct NewSupplier {
    pub code: String,
    pub name: String,
    pub contact_name: String,
    pub email: String,
    pub phone: String,
    pub address_line1: String,
    pub address_line2: String,
    pub address_line3: String,
    pub locality: String,
    pub postcode: String,
    pub country_iso: String,
    pub admin1_code: String,
    pub active: bool,
}
impl Default for NewSupplier {
    fn default() -> Self {
        Self {
            code: String::new(),
            name: String::new(),
            contact_name: String::new(),
            email: String::new(),
            phone: String::new(),
            address_line1: String::new(),
            address_line2: String::new(),
            address_line3: String::new(),
            locality: String::new(),
            postcode: String::new(),
            country_iso: String::new(),
            admin1_code: String::new(),
            active: true,
        }
    }
}

/// A change to a supplier's details or `active` flag (Bilimbi
/// `update_changeset/2`): only the fields given change, and its code never
/// does. A blank optional text clears it; the name stays required.
#[derive(Clone, Debug, Default)]
pub struct SupplierChanges {
    pub name: Option<String>,
    pub contact_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address_line1: Option<String>,
    pub address_line2: Option<String>,
    pub address_line3: Option<String>,
    pub locality: Option<String>,
    pub postcode: Option<String>,
    pub country_iso: Option<String>,
    pub admin1_code: Option<String>,
    pub active: Option<bool>,
}

/// A company's tax code: a code fixed for good, a name, and a rate in
/// percent with up to four decimal places.
#[derive(Clone, Debug)]
pub struct TaxCode {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub rate: Decimal,
    pub active: bool,
    /// Operating company that owns this tax code. Never 0.
    pub company_id: i64,
}

/// A tax code as a form submits it; `rate` is the text typed, validated here.
#[derive(Clone, Debug)]
pub struct NewTaxCode {
    pub code: String,
    pub name: String,
    pub rate: String,
    pub active: bool,
}
impl Default for NewTaxCode {
    fn default() -> Self {
        Self {
            code: String::new(),
            name: String::new(),
            rate: String::new(),
            active: true,
        }
    }
}

/// A change to a tax code's `name`, `rate` or `active` flag; only the fields
/// given change, and its code never does. Lines already written keep the
/// rate they snapshotted.
#[derive(Clone, Debug, Default)]
pub struct TaxCodeChanges {
    pub name: Option<String>,
    pub rate: Option<String>,
    pub active: Option<bool>,
}

/// The statuses a purchase request moves through: the one fixed
/// classification, persisted under these names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestStatus {
    Draft,
    Submitted,
    Approved,
    Rejected,
    Cancelled,
}
impl RequestStatus {
    pub const ALL: [Self; 5] = [
        Self::Draft,
        Self::Submitted,
        Self::Approved,
        Self::Rejected,
        Self::Cancelled,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// A purchase request: a numbered ask to buy, its lines, and (from
/// [`Purchasing::get_request`]) its status history, oldest event first.
/// `needed_on` is an ISO date (`YYYY-MM-DD`).
#[derive(Clone, Debug)]
pub struct Request {
    pub id: i64,
    pub request_number: i64,
    pub status: RequestStatus,
    pub title: String,
    pub justification: Option<String>,
    pub needed_on: Option<String>,
    pub currency_code: Option<String>,
    /// The decimals its estimate is rounded to and shown with.
    pub minor_units: u32,
    pub category: Option<String>,
    pub version: i64,
    pub approval_request_id: Option<i64>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub submitted_by_user_id: Option<i64>,
    pub submitted_at: Option<SystemTime>,
    pub decided_by_user_id: Option<i64>,
    pub decided_at: Option<SystemTime>,
    pub decision_reason: Option<String>,
    /// Tenant-defined values for record type `purchase_request`.
    pub custom_fields: serde_json::Map<String, serde_json::Value>,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    /// Operating company that owns this request. Never 0.
    pub company_id: i64,
    pub lines: Vec<RequestLine>,
    pub events: Vec<RequestEvent>,
}
impl Request {
    /// The sum of the priced lines, each rounded to the currency's decimals.
    pub fn estimated_total(&self) -> Decimal {
        let mut totals = money::Totals::default();
        for line in &self.lines {
            let price = line.estimated_unit_price.unwrap_or_default();
            totals.add(line.quantity, price, None, self.minor_units);
        }
        money::round(totals.total, self.minor_units)
    }
}

/// One line of a request: what is needed, how much, and in which unit. The
/// item is described as text with an optional free reference into any
/// catalogue; Purchasing never resolves it.
#[derive(Clone, Debug)]
pub struct RequestLine {
    pub id: i64,
    pub line_number: i32,
    pub description: String,
    pub external_item_ref: Option<String>,
    pub quantity: Decimal,
    pub unit: String,
    pub estimated_unit_price: Option<Decimal>,
}

/// One append-only history row: the creation (`from_status` absent) or a
/// transition, with its actor, any impersonator, the reason given and the
/// time the database recorded it.
#[derive(Clone, Debug)]
pub struct RequestEvent {
    pub id: i64,
    pub from_status: Option<RequestStatus>,
    pub to_status: RequestStatus,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub reason: Option<String>,
    pub occurred_at: SystemTime,
}

/// A request as a form submits it; a draft may have no lines yet.
#[derive(Clone, Debug, Default)]
pub struct NewRequest {
    pub title: String,
    pub justification: String,
    pub needed_on: String,
    pub currency_code: String,
    pub category: String,
    pub lines: Vec<NewRequestLine>,
    /// A patch of tenant-defined values. Empty keeps nothing on create.
    pub custom_fields: serde_json::Map<String, serde_json::Value>,
}

/// A request line as a form submits it; `quantity` is the text typed.
#[derive(Clone, Debug, Default)]
pub struct NewRequestLine {
    pub description: String,
    pub external_item_ref: String,
    pub quantity: String,
    pub unit: String,
    pub estimated_unit_price: String,
}

/// A change to a draft request: only the fields given change, and `lines`,
/// when given, replaces every line.
#[derive(Clone, Debug, Default)]
pub struct RequestChanges {
    pub title: Option<String>,
    pub justification: Option<String>,
    pub needed_on: Option<String>,
    pub currency_code: Option<String>,
    pub category: Option<String>,
    pub lines: Option<Vec<NewRequestLine>>,
    /// A patch of tenant-defined values. Empty keeps the stored object.
    pub custom_fields: serde_json::Map<String, serde_json::Value>,
}

/// Which requests [`Purchasing::list_requests`] returns: one status or all,
/// and at most `limit` (1 to [`MAX_LIMIT`], default [`DEFAULT_LIMIT`]).
#[derive(Clone, Copy, Debug)]
pub struct RequestQuery {
    pub status: Option<RequestStatus>,
    pub limit: i64,
}
impl Default for RequestQuery {
    fn default() -> Self {
        Self {
            status: None,
            limit: DEFAULT_LIMIT,
        }
    }
}

/// The rows a list returns unless asked otherwise, and the most it returns.
pub const DEFAULT_LIMIT: i64 = 100;
pub const MAX_LIMIT: i64 = 500;

/// Bilimbi `write/4`: [`Purchasing::begin`], then `$body` (an async write
/// on `&mut $tx` answering an [`Outcome`]), committed when saved and rolled
/// back otherwise.
macro_rules! write {
    ($self:ident, $db:ident, $scope:expr, $company_id:expr, $capability:expr, $action:literal, |$tx:ident| $body:expr) => {{
        let client = $db.get_mut().await?;
        let Some(mut $tx) = $self
            .begin(client, $scope, $company_id, $capability, $action)
            .await?
        else {
            return Ok(Outcome::CompanyArchived);
        };
        let outcome = $body.await?;
        finish($tx, &outcome).await?;
        Ok(outcome)
    }};
}

/// Publish the final state under the same company/order lock and commit.
macro_rules! order_write {
    ($self:ident, $db:ident, $scope:ident, $company:ident, $order:ident, $cap:ident, $action:literal, |$tx:ident| $body:expr) => {
        write!($self, $db, $scope, $company, $cap, $action, |$tx| async {
            let before = order_events::before(&$tx, $company, $order).await?;
            let outcome = $body.await?;
            order_events::publish(&$self.events, &mut $tx, $company, before, &outcome).await?;
            Ok::<_, Error>(outcome)
        })
    };
}

/// The facade (Bilimbi `Bilimbi.SupplyChain.Purchasing`).
#[derive(Clone)]
pub struct Purchasing {
    mutations: Arc<MutationBoundary>,
    events: Arc<Events>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    notifications: Arc<bilibi_notifications::NotificationBoundary>,
    media: Arc<bilibi_media::Media>,
}
impl Purchasing {
    pub(crate) fn new(
        mutations: Arc<MutationBoundary>,
        events: Arc<Events>,
        parties: Arc<bilibi_tenancy::PartyProofs>,
        notifications: Arc<bilibi_notifications::NotificationBoundary>,
        media: Arc<bilibi_media::Media>,
    ) -> Self {
        Self {
            mutations,
            events,
            parties,
            notifications,
            media,
        }
    }

    /// The company's suppliers ordered by code; `active_only` keeps the active
    /// ones. Capability [`VIEW`].
    pub async fn list_suppliers(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        active_only: bool,
    ) -> Result<Vec<Supplier>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        suppliers::list(&**client, scope.tenant(), company_id, active_only).await
    }

    /// Suppliers in each company of `companies`. An empty slice returns no
    /// rows. Company 0 is not found. Every id must be an operating company
    /// where the actor holds [`VIEW`]. A current company is not required.
    pub async fn list_suppliers_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        active_only: bool,
    ) -> Result<Vec<Supplier>> {
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        prove_companies(&**client, scope, companies, VIEW).await?;
        suppliers::list_in(&**client, scope.tenant(), companies, active_only).await
    }

    /// Vendor relationships that are not purchasing rows yet.
    pub(crate) async fn list_shared_parties(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<suppliers::SharedParty>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        suppliers::shared_parties(&**client, scope.tenant(), company_id).await
    }

    /// Adds a supplier: `code` (unique in the company, fixed for good), `name`,
    /// and optional contact and address facts. Capability [`CONFIGURE`].
    pub async fn create_supplier(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        supplier: &NewSupplier,
    ) -> Result<Outcome<Supplier>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.purchasing.supplier.create",
            |tx| suppliers::create(
                &mut tx,
                scope,
                &self.parties,
                &self.events,
                scope.tenant(),
                company_id,
                supplier
            )
        )
    }

    /// Adds a supplier for a Core company that already exists: `party_id` is
    /// the company the supplier is, and no Core company is created. When the
    /// buying company already has a supplier for that party, returns it
    /// unchanged. Capability [`CONFIGURE`].
    pub async fn create_supplier_for_party(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        party_id: i64,
        supplier: &NewSupplier,
    ) -> Result<Outcome<Supplier>> {
        let client = db.get_mut().await?;
        let Some(mut tx) = self
            .begin(
                client,
                scope,
                company_id,
                CONFIGURE,
                "supply_chain.purchasing.supplier.create_for_party",
            )
            .await?
        else {
            return Ok(Outcome::CompanyArchived);
        };
        if let Some(existing) =
            suppliers::get_by_party(tx.sql(), scope.tenant(), company_id, party_id).await?
        {
            tx.rollback().await?;
            return Ok(Outcome::Saved(existing));
        }
        let outcome = suppliers::create_for_party(
            &mut tx,
            scope,
            &self.parties,
            &self.events,
            scope.tenant(),
            company_id,
            party_id,
            supplier,
        )
        .await?;
        finish(tx, &outcome).await?;
        Ok(outcome)
    }

    /// One supplier of the company. Capability [`VIEW`].
    pub async fn get_supplier(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
    ) -> Result<Option<Supplier>> {
        let client = db.get().await?;
        self.get_supplier_on(&**client, scope, company_id, supplier_id)
            .await
    }

    /// The same authorized supplier read on the caller's client, including its
    /// uncommitted writes. Receiving uses this inside its company lock.
    pub async fn get_supplier_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
    ) -> Result<Option<Supplier>> {
        authorize(client, scope, company_id, VIEW).await?;
        if supplier_id < 1 {
            return Ok(None);
        }
        suppliers::get(client, scope.tenant(), company_id, supplier_id).await
    }

    /// Changes a supplier's details or `active` flag; its code never changes.
    /// An inactive supplier takes no new orders; its orders and history stay.
    /// Capability [`CONFIGURE`].
    pub async fn update_supplier(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
        changes: &SupplierChanges,
    ) -> Result<Outcome<Supplier>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.purchasing.supplier.update",
            |tx| suppliers::update(&mut tx, scope.tenant(), company_id, supplier_id, changes)
        )
    }

    /// The company's tax codes ordered by code; `active_only` keeps the active
    /// ones. Capability [`VIEW`].
    pub async fn list_tax_codes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        active_only: bool,
    ) -> Result<Vec<TaxCode>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        tax_codes::list(&**client, scope.tenant(), company_id, active_only).await
    }

    /// Tax codes in each company of `companies`. An empty slice returns no
    /// rows. Company 0 is not found. Every id must be an operating company
    /// where the actor holds [`VIEW`]. A current company is not required.
    pub async fn list_tax_codes_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        active_only: bool,
    ) -> Result<Vec<TaxCode>> {
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        prove_companies(&**client, scope, companies, VIEW).await?;
        tax_codes::list_in(&**client, scope.tenant(), companies, active_only).await
    }

    /// Adds a tax code: `code` (unique in the company, fixed for good), `name`
    /// and `rate`, a percentage from 0 to 100 with up to four decimal places.
    /// Capability [`CONFIGURE`].
    pub async fn create_tax_code(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        tax_code: &NewTaxCode,
    ) -> Result<Outcome<TaxCode>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.purchasing.tax_code.create",
            |tx| tax_codes::create(&mut tx, scope.tenant(), company_id, tax_code)
        )
    }

    /// Changes a tax code's `name`, `rate` or `active` flag; its code never
    /// changes, and lines already written keep the rate they snapshotted.
    /// Capability [`CONFIGURE`].
    pub async fn update_tax_code(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        tax_code_id: i64,
        changes: &TaxCodeChanges,
    ) -> Result<Outcome<TaxCode>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.purchasing.tax_code.update",
            |tx| tax_codes::update(&mut tx, scope.tenant(), company_id, tax_code_id, changes)
        )
    }

    /// The company's purchase requests with their lines (no history), newest
    /// number first. A `limit` outside 1 to [`MAX_LIMIT`] is
    /// `Error::Invalid`. Capability [`VIEW`].
    pub async fn list_requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: RequestQuery,
    ) -> Result<Vec<Request>> {
        if !(1..=MAX_LIMIT).contains(&query.limit) {
            return Err(Error::Invalid);
        }
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        requests::list(&**client, scope, company_id, query).await
    }

    /// Purchase requests in each company of `companies`. An empty slice returns
    /// no rows. Company 0 is not found. Every id must be an operating company
    /// where the actor holds [`VIEW`]. A current company is not required.
    pub async fn list_requests_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: RequestQuery,
    ) -> Result<Vec<Request>> {
        if !(1..=MAX_LIMIT).contains(&query.limit) {
            return Err(Error::Invalid);
        }
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        prove_companies(&**client, scope, companies, VIEW).await?;
        requests::list_in(&**client, scope, companies, query).await
    }

    /// One purchase request with its lines and its status history, oldest
    /// event first. Capability [`VIEW`].
    pub async fn get_request(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Option<Request>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        requests::get(&**client, scope, company_id, request_id).await
    }

    /// One purchase request in the tenant, authorized against the company that
    /// owns it. A missing request is `Ok(None)`. A desk is not required.
    pub async fn get_request_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        request_id: i64,
    ) -> Result<Option<Request>> {
        if request_id < 1 {
            return Ok(None);
        }
        let client = db.get().await?;
        let Some((company, _)) =
            requests::load_by_id(&**client, scope.tenant(), request_id, false).await?
        else {
            return Ok(None);
        };
        authorize(&**client, scope, company, VIEW).await?;
        requests::get(&**client, scope, company, request_id).await
    }

    /// Creates a draft purchase request: `title`, optional `justification`
    /// and `needed_on`, and lines, each a description, quantity and unit
    /// with an optional external item reference. A draft may have no lines
    /// yet; submission needs at least one. Capability [`MANAGE_REQUESTS`].
    pub async fn create_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request: &NewRequest,
    ) -> Result<Outcome<Request>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_REQUESTS,
            "supply_chain.purchasing.request.create",
            |tx| requests::create(&mut tx, scope, company_id, request)
        )
    }

    /// Changes a draft request's title, justification or date, and replaces
    /// its lines when `lines` is given. A request that is no longer a draft
    /// is refused as an invalid transition. Capability [`MANAGE_REQUESTS`].
    pub async fn update_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        changes: &RequestChanges,
    ) -> Result<Outcome<Request>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_REQUESTS,
            "supply_chain.purchasing.request.update",
            |tx| requests::update(&mut tx, scope, company_id, request_id, changes)
        )
    }

    /// Submits a draft request for approval; it needs at least one line.
    /// Capability [`MANAGE_REQUESTS`].
    pub async fn submit_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Outcome<Request>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_REQUESTS,
            "supply_chain.purchasing.request.submit",
            |tx| requests::submit(&mut tx, scope, company_id, request_id)
        )
    }

    /// Approves a submitted request, with an optional `reason` (blank for
    /// none). The approver is not the person who submitted it. Capability
    /// [`APPROVE_REQUESTS`].
    pub async fn approve_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        reason: &str,
    ) -> Result<Outcome<Request>> {
        write!(
            self,
            db,
            scope,
            company_id,
            APPROVE_REQUESTS,
            "supply_chain.purchasing.request.approve",
            |tx| requests::decide(
                &mut tx,
                scope,
                company_id,
                request_id,
                RequestStatus::Approved,
                reason
            )
        )
    }

    /// Rejects a submitted request; a `reason` is required and the requester
    /// sees it. The rejecter is not the person who submitted it. Capability
    /// [`APPROVE_REQUESTS`].
    pub async fn reject_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        reason: &str,
    ) -> Result<Outcome<Request>> {
        write!(
            self,
            db,
            scope,
            company_id,
            APPROVE_REQUESTS,
            "supply_chain.purchasing.request.reject",
            |tx| requests::decide(
                &mut tx,
                scope,
                company_id,
                request_id,
                RequestStatus::Rejected,
                reason
            )
        )
    }

    /// Cancels a draft, submitted or approved request; a `reason` is
    /// required. Capability [`MANAGE_REQUESTS`].
    pub async fn cancel_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        reason: &str,
    ) -> Result<Outcome<Request>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_REQUESTS,
            "supply_chain.purchasing.request.cancel",
            |tx| requests::cancel(&mut tx, scope, company_id, request_id, reason)
        )
    }

    /// Creates a draft purchase order from an approved request: the header
    /// as for [`Purchasing::create_order`] and `lines`, or `None` to copy the
    /// request's lines at a unit price of zero, to be priced on the draft.
    /// The order records the request; a request may be ordered more than once
    /// (from two suppliers, say). Capability [`MANAGE_ORDERS`].
    pub async fn create_order_from_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        order: &OrderFromRequest,
    ) -> Result<Outcome<Order>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.create_from_request",
            |tx| order_lifecycle::create_from_request(
                &mut tx, scope, company_id, request_id, order
            )
        )
    }

    /// The company's purchase orders with their current lines and totals (no
    /// history), newest number first. A `limit` outside 1 to [`MAX_LIMIT`] or
    /// a `supplier_id` below 1 is `Error::Invalid`. Capability [`VIEW`].
    pub async fn list_orders(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: OrderQuery,
    ) -> Result<Vec<Order>> {
        if !(1..=MAX_LIMIT).contains(&query.limit) || query.supplier_id.is_some_and(|id| id < 1) {
            return Err(Error::Invalid);
        }
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        orders::list(&**client, scope, company_id, query).await
    }

    /// Purchase orders in each company of `companies`. An empty slice returns
    /// no rows. Company 0 is not found. Every id must be an operating company
    /// where the actor holds [`VIEW`]; a missing grant is `Error::Forbidden`.
    /// A current company is not required.
    pub async fn list_orders_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: OrderQuery,
    ) -> Result<Vec<Order>> {
        if !(1..=MAX_LIMIT).contains(&query.limit) || query.supplier_id.is_some_and(|id| id < 1) {
            return Err(Error::Invalid);
        }
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        prove_companies(&**client, scope, companies, VIEW).await?;
        orders::list_in(&**client, scope, companies, query).await
    }

    /// Operating companies where `scope` holds `key`, named by Core Company's
    /// directory. A desk is not a grant. Trading partners are not included.
    /// Names come from that directory, never from a query of `companies` here.
    pub async fn companies_holding(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        key: &str,
    ) -> Result<Vec<bilibi_tenancy::NamedOrganisation>> {
        self.parties
            .work_organisations(client, scope, &[key])
            .await
            .map(|named| {
                named
                    .into_iter()
                    .filter(|company| company.id.get() > 0)
                    .collect()
            })
    }

    /// Proves each id is a live company of the tenant where `scope` holds `key`.
    pub async fn prove_listed(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        companies: &[i64],
        key: &str,
    ) -> Result<()> {
        prove_companies(client, scope, companies, key).await
    }

    /// One purchase order in the tenant, authorized against the company that
    /// owns it. A missing order is `Ok(None)`.
    pub async fn get_order_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        order_id: i64,
    ) -> Result<Option<Order>> {
        if order_id < 1 {
            return Err(Error::NotFound);
        }
        let client = db.get().await?;
        let Some(company) = orders::company_of(&**client, scope.tenant(), order_id).await? else {
            return Ok(None);
        };
        self.get_order_on(&**client, scope, company, order_id).await
    }

    /// One purchase order: its header and supplier, current lines with
    /// totals, status history and amendments (oldest first), each amendment
    /// with the lines it added and the IDs of those it superseded. Capability
    /// [`VIEW`].
    pub async fn get_order(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
    ) -> Result<Option<Order>> {
        let client = db.get().await?;
        self.get_order_on(&**client, scope, company_id, order_id)
            .await
    }

    /// The same authorized read on the caller's client, including its
    /// uncommitted writes. Receiving uses this inside its company lock.
    pub async fn get_order_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        order_id: i64,
    ) -> Result<Option<Order>> {
        authorize(client, scope, company_id, VIEW).await?;
        orders::get(client, scope, company_id, order_id).await
    }

    /// The order's status and current lines' received quantities in the
    /// company, for checking a receipt reversal without [`VIEW`]. Capability
    /// [`RECEIVE_ORDERS`].
    pub async fn order_receipt_state_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        order_id: i64,
    ) -> Result<Option<OrderReceiptState>> {
        authorize(client, scope, company_id, RECEIVE_ORDERS).await?;
        orders::receipt_state(client, scope.tenant(), company_id, order_id).await
    }

    /// The order with this `order_number` in the company, as
    /// [`Purchasing::get_order`] returns it. Capability [`VIEW`].
    pub async fn find_order_by_number(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        order_number: i64,
    ) -> Result<Option<Order>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        orders::find_by_number(&**client, scope, company_id, order_number).await
    }

    /// One current or superseded order line with the facts another module
    /// matches against: the line and its order's ID, number, status, supplier
    /// and currency. Capability [`VIEW`]. The same read answers the
    /// `supply_chain/purchasing.order_line` port on the caller's client.
    pub async fn get_order_line(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        line_id: i64,
    ) -> Result<Option<OrderLineFacts>> {
        let client = db.get().await?;
        order_line(&**client, scope, company_id, line_id).await
    }

    /// Creates a draft purchase order: `supplier_id` (an active supplier of
    /// the company), `currency_code` (three letters, stored upper-cased),
    /// optional `reference`, `notes` and `expected_on`, and lines, each a
    /// description, quantity, unit and unit price with an optional external
    /// item reference and tax code (an active one, whose rate the line
    /// snapshots). A draft may have no lines yet. Capability
    /// [`MANAGE_ORDERS`].
    pub async fn create_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order: &NewOrder,
    ) -> Result<Outcome<Order>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.create",
            |tx| order_lifecycle::create(&mut tx, scope, company_id, order)
        )
    }

    /// Records an order that finished before the company started here and
    /// takes it to sent in one step, so opening receipts can name it. It was
    /// approved in the previous system, so nobody approves it again. It
    /// publishes no order event, so a bill naming it is held instead of
    /// matched. The same `opening_reference` records once. Capability
    /// [`RECORD_OPENING_ORDERS`].
    pub async fn record_opening_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order: &NewOpeningOrder,
    ) -> Result<Outcome<OpeningOrder>> {
        write!(
            self,
            db,
            scope,
            company_id,
            RECORD_OPENING_ORDERS,
            "supply_chain.purchasing.order.record_opening",
            |tx| opening_orders::record(&mut tx, scope, company_id, order)
        )
    }

    /// [`Self::record_opening_order`] in the transaction of the caller, for a
    /// loader that saves its own record beside the order. It never commits,
    /// and the caller must roll back every refusal and error.
    pub async fn record_opening_order_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        order: &NewOpeningOrder,
    ) -> Result<Outcome<OpeningOrder>> {
        if !order_changes::caller_transaction(tx, scope, company_id, RECORD_OPENING_ORDERS).await? {
            return Ok(Outcome::CompanyArchived);
        }
        opening_orders::record(tx, scope, company_id, order).await
    }

    /// Changes a draft order's given header fields, and replaces its lines
    /// when `lines` is given. An order that is no longer a draft is refused
    /// as an invalid transition. Capability [`MANAGE_ORDERS`].
    pub async fn update_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        changes: &OrderChanges,
    ) -> Result<Outcome<Order>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.update",
            |tx| order_lifecycle::update(&mut tx, scope, company_id, order_id, changes)
        )
    }

    /// Submits a draft order for approval; it needs at least one line and an
    /// active supplier. Capability [`MANAGE_ORDERS`].
    pub async fn submit_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.submit",
            |tx| order_lifecycle::submit(&mut tx, scope, company_id, order_id)
        )
    }

    /// Approves a submitted order, with an optional `reason` (blank for
    /// none). The approver is not the person who submitted it. From here on
    /// the order changes only through [`Purchasing::amend_order`]. Capability
    /// [`APPROVE_ORDERS`].
    pub async fn approve_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        reason: &str,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            APPROVE_ORDERS,
            "supply_chain.purchasing.order.approve",
            |tx| order_lifecycle::approve(&mut tx, scope, company_id, order_id, reason)
        )
    }

    /// Returns a submitted order to draft so it can be corrected and
    /// resubmitted; a `reason` is required. An amended order keeps its trail,
    /// so it is approved or cancelled instead. Capability [`APPROVE_ORDERS`].
    pub async fn return_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        reason: &str,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            APPROVE_ORDERS,
            "supply_chain.purchasing.order.return",
            |tx| order_lifecycle::return_to_draft(&mut tx, scope, company_id, order_id, reason)
        )
    }

    /// Marks an approved order as sent to its supplier. Capability
    /// [`MANAGE_ORDERS`].
    pub async fn send_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.send",
            |tx| order_lifecycle::send(&mut tx, scope, company_id, order_id)
        )
    }

    /// Closes a sent or partially received order, for example short of its
    /// ordered quantities; a `reason` is required. An order whose lines are
    /// all received closes by itself in [`Purchasing::record_receipt`].
    /// Capability [`MANAGE_ORDERS`].
    pub async fn close_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        reason: &str,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.close",
            |tx| order_lifecycle::close(&mut tx, scope, company_id, order_id, reason)
        )
    }

    /// Cancels an order that is not closed or cancelled; a `reason` is
    /// required. An order that was ever approved also needs
    /// [`APPROVE_ORDERS`] (`Error::Forbidden` without it), and one with goods
    /// received against a current line is refused as `GoodsReceived`.
    /// Capability [`MANAGE_ORDERS`].
    pub async fn cancel_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        reason: &str,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.cancel",
            |tx| order_lifecycle::cancel(&mut tx, scope, company_id, order_id, reason)
        )
    }

    /// Amends an approved or sent order: records the amendment with its
    /// `reason`, replaces the current lines (at least one; the superseded
    /// ones stay, marked with the amendment) and applies any `reference`,
    /// `notes` or `expected_on` given. A change to the lines returns the
    /// order to submitted for a fresh approval by someone else; a change to
    /// the header facts alone keeps its status. Capability [`MANAGE_ORDERS`].
    pub async fn amend_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        amendment: &OrderAmendment,
    ) -> Result<Outcome<Order>> {
        order_write!(
            self,
            db,
            scope,
            company_id,
            order_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.order.amend",
            |tx| order_changes::amend(&mut tx, scope, company_id, order_id, amendment, None, None)
        )
    }

    /// Agent commits participate in the plan's transaction, never a second one.
    /// The count fences multiple amendments to the same order in one plan, and
    /// `expected_pricing` fences changed tax rates or agreement prices.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn amend_order_in(
        events: &Events,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        amendment: &OrderAmendment,
        expected_amendment_count: i32,
        expected_pricing: Option<&str>,
    ) -> Result<Outcome<Order>> {
        if !crate::agent_operations::guard::open(tx, scope, company_id, MANAGE_ORDERS).await? {
            return Ok(Outcome::CompanyArchived);
        }
        let before = order_events::before(tx, company_id, order_id).await?;
        let outcome = order_changes::amend(
            tx,
            scope,
            company_id,
            order_id,
            amendment,
            Some(expected_amendment_count),
            expected_pricing,
        )
        .await?;
        order_events::publish(events, tx, company_id, before, &outcome).await?;
        Ok(outcome)
    }

    /// Records goods received against a sent or partially received order:
    /// each line adds to a current line's received quantity, which stays
    /// within the ordered quantity raised by `tolerance_percent` (0 to 100,
    /// the over-receipt tolerance the caller's company configured). A sent
    /// order becomes partially received; one whose current lines are all
    /// received in full closes. Receiving's seam. Capability
    /// [`RECEIVE_ORDERS`].
    pub async fn record_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        lines: &[ReceiptLine],
        tolerance_percent: Decimal,
    ) -> Result<Outcome<Order>> {
        write!(
            self,
            db,
            scope,
            company_id,
            RECEIVE_ORDERS,
            "supply_chain.purchasing.order.record_receipt",
            |tx| self.record_receipt_in(
                &mut tx,
                scope,
                company_id,
                order_id,
                lines,
                tolerance_percent
            )
        )
    }

    /// Takes back goods recorded as received against a partially received
    /// or closed order when a receipt is reversed: each line subtracts from
    /// a current line's received quantity, never below zero, and a `reason`
    /// is required. A closed order goes back to partially received.
    /// Receiving's seam. Capability [`RECEIVE_ORDERS`].
    pub async fn reverse_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        lines: &[ReceiptLine],
        reason: &str,
    ) -> Result<Outcome<Order>> {
        write!(
            self,
            db,
            scope,
            company_id,
            RECEIVE_ORDERS,
            "supply_chain.purchasing.order.reverse_receipt",
            |tx| self.reverse_receipt_in(&mut tx, scope, company_id, order_id, lines, reason)
        )
    }

    /// Participates in the caller's mutation transaction; never commits it.
    /// The caller must roll back every refusal/error, including its own
    /// earlier writes. Attribution must match the sealed scope. Receiving's
    /// receipt, order changes, audit and outbox then commit together.
    pub async fn record_receipt_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        lines: &[ReceiptLine],
        tolerance_percent: Decimal,
    ) -> Result<Outcome<Order>> {
        if !order_changes::caller_transaction(tx, scope, company_id, RECEIVE_ORDERS).await? {
            return Ok(Outcome::CompanyArchived);
        }
        let before = order_events::before(tx, company_id, order_id).await?;
        let outcome = order_changes::record_receipt(
            tx,
            scope,
            company_id,
            order_id,
            lines,
            tolerance_percent,
        )
        .await?;
        order_events::publish(&self.events, tx, company_id, before, &outcome).await?;
        Ok(outcome)
    }

    /// The reversal counterpart of [`Self::record_receipt_in`], with the
    /// same authorization, attribution and rollback contract.
    pub async fn reverse_receipt_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
        lines: &[ReceiptLine],
        reason: &str,
    ) -> Result<Outcome<Order>> {
        if !order_changes::caller_transaction(tx, scope, company_id, RECEIVE_ORDERS).await? {
            return Ok(Outcome::CompanyArchived);
        }
        let before = order_events::before(tx, company_id, order_id).await?;
        let outcome =
            order_changes::reverse_receipt(tx, scope, company_id, order_id, lines, reason).await?;
        order_events::publish(&self.events, tx, company_id, before, &outcome).await?;
        Ok(outcome)
    }

    // -- Delivery portal ---------------------------------------------------

    /// The company's forwarders ordered by code. Capability [`VIEW`].
    pub async fn list_forwarders(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        active_only: bool,
    ) -> Result<Vec<Forwarder>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        forwarders::list(&**client, scope.tenant(), company_id, active_only).await
    }

    /// Adds a forwarder, with its Core organisation. Capability [`CONFIGURE`].
    pub async fn create_forwarder(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewForwarder,
    ) -> Result<Outcome<Forwarder>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.purchasing.forwarder.create",
            |tx| forwarders::create(
                &mut tx,
                scope,
                &self.parties,
                scope.tenant(),
                company_id,
                input
            )
        )
    }

    /// Changes a forwarder's details or `active` flag. Capability [`CONFIGURE`].
    pub async fn update_forwarder(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        forwarder_id: i64,
        changes: &ForwarderChanges,
    ) -> Result<Outcome<Forwarder>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.purchasing.forwarder.update",
            |tx| forwarders::update(&mut tx, scope.tenant(), company_id, forwarder_id, changes)
        )
    }

    /// The company's delivery notices, newest number first, with lines,
    /// history and freight bills. Capability [`VIEW`].
    pub async fn list_delivery_notices(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: DeliveryQuery,
    ) -> Result<Vec<DeliveryNotice>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        delivery::list_notices(&**client, scope, company_id, query).await
    }

    /// Staff accept or reject a submitted notice; a rejection needs a reason.
    /// Capability [`APPROVE_ORDERS`]. The supplier who submitted it is told.
    pub async fn decide_delivery_notice(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        notice_id: i64,
        accept: bool,
        reason: Option<&str>,
    ) -> Result<Outcome<DeliveryNotice>> {
        write!(
            self,
            db,
            scope,
            company_id,
            APPROVE_ORDERS,
            "supply_chain.purchasing.delivery_notice.decide",
            |tx| async {
                let Some(locked) = delivery::lock_notice(
                    &mut tx,
                    scope.tenant(),
                    notice_id,
                    Some(company_id),
                    None,
                    None,
                )
                .await?
                else {
                    return Ok::<_, Error>(Outcome::Refused(Refusal::DeliveryNotFound));
                };
                let outcome = delivery_writes::decide_notice(
                    &mut tx,
                    scope,
                    notice_id,
                    &locked,
                    accept,
                    reason,
                    orders::actor(scope),
                )
                .await?;
                if let Outcome::Saved(notice) = &outcome {
                    let title = format!(
                        "Delivery notice {} was {}.",
                        notice.notice_number,
                        if accept { "accepted" } else { "rejected" }
                    );
                    self.notifications
                        .notify(
                            &mut tx,
                            scope,
                            &[notice.created_by_user_id],
                            &bilibi_notifications::Notice::new(title)
                                .url("/portal/supply-chain/notices"),
                        )
                        .await?;
                }
                Ok(outcome)
            }
        )
    }

    /// Staff assign the forwarder that carries a notice. Capability
    /// [`MANAGE_ORDERS`].
    pub async fn assign_forwarder(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        notice_id: i64,
        forwarder_id: i64,
    ) -> Result<Outcome<DeliveryNotice>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.delivery_notice.assign",
            |tx| delivery_writes::assign_forwarder(
                &mut tx,
                scope,
                company_id,
                notice_id,
                forwarder_id
            )
        )
    }

    /// Staff accept or reject a submitted freight bill; a rejection needs a
    /// reason. Capability [`APPROVE_ORDERS`]. The forwarder is told.
    pub async fn decide_freight_bill(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        bill_id: i64,
        accept: bool,
        reason: Option<&str>,
    ) -> Result<Outcome<FreightBill>> {
        write!(
            self,
            db,
            scope,
            company_id,
            APPROVE_ORDERS,
            "supply_chain.purchasing.freight_bill.decide",
            |tx| async {
                let Some(locked) =
                    freight::lock(&mut tx, scope.tenant(), bill_id, Some(company_id), None).await?
                else {
                    return Ok::<_, Error>(Outcome::Refused(Refusal::FreightBillNotFound));
                };
                let outcome = freight::decide(
                    &mut tx,
                    scope,
                    bill_id,
                    &locked,
                    accept,
                    reason,
                    orders::actor(scope),
                )
                .await?;
                if let Outcome::Saved(bill) = &outcome {
                    let title = format!(
                        "Freight bill {} was {}.",
                        bill.bill_number,
                        if accept { "accepted" } else { "rejected" }
                    );
                    self.notifications
                        .notify(
                            &mut tx,
                            scope,
                            &[bill.created_by_user_id],
                            &bilibi_notifications::Notice::new(title)
                                .url("/portal/supply-chain/freight-bills"),
                        )
                        .await?;
                }
                Ok(outcome)
            }
        )
    }

    // -- Supplier portal ---------------------------------------------------

    /// The supplier's own open purchase orders. Portal capability
    /// `supply-chain.purchasing.portal.supplier.view`.
    pub async fn portal_supplier_orders(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
    ) -> Result<Vec<Order>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_SUPPLIER_VIEW)
            .await?;
        let party = delivery_portal::supplier(&**client, portal).await?;
        delivery_portal::supplier_orders(&**client, portal, &party).await
    }

    /// One of the supplier's own open orders, or `None`.
    pub async fn portal_supplier_order(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
        order_id: i64,
    ) -> Result<Option<Order>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_SUPPLIER_VIEW)
            .await?;
        let party = delivery_portal::supplier(&**client, portal).await?;
        delivery_portal::supplier_order(&**client, portal, &party, order_id).await
    }

    /// The supplier's own delivery notices.
    pub async fn portal_supplier_notices(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
        limit: i64,
    ) -> Result<Vec<DeliveryNotice>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_SUPPLIER_VIEW)
            .await?;
        let party = delivery_portal::supplier(&**client, portal).await?;
        delivery_portal::supplier_notices(&**client, portal, &party, limit).await
    }

    /// One of the supplier's own notices, or `None`.
    pub async fn portal_supplier_notice(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
        notice_id: i64,
    ) -> Result<Option<DeliveryNotice>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_SUPPLIER_VIEW)
            .await?;
        let party = delivery_portal::supplier(&**client, portal).await?;
        delivery_portal::supplier_notice(&**client, portal, &party, notice_id).await
    }

    /// The supplier creates a draft notice against its own open order.
    pub async fn portal_create_notice(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        input: &NewDeliveryNotice,
    ) -> Result<Outcome<DeliveryNotice>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_SUPPLIER_MANAGE,
            )
            .await?;
        }
        delivery_portal::create_supplier_notice(self, db, portal, input).await
    }

    /// The supplier edits its own draft notice.
    pub async fn portal_update_notice(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        notice_id: i64,
        changes: &DeliveryChanges,
    ) -> Result<Outcome<DeliveryNotice>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_SUPPLIER_MANAGE,
            )
            .await?;
        }
        delivery_portal::supplier_notice_write(
            self,
            db,
            portal,
            notice_id,
            delivery_portal::NoticeAction::Update(changes),
        )
        .await
    }

    /// The supplier submits its own draft notice; staff are told.
    pub async fn portal_submit_notice(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        notice_id: i64,
    ) -> Result<Outcome<DeliveryNotice>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_SUPPLIER_MANAGE,
            )
            .await?;
        }
        delivery_portal::supplier_notice_write(
            self,
            db,
            portal,
            notice_id,
            delivery_portal::NoticeAction::Submit,
        )
        .await
    }

    /// The supplier cancels its own draft notice.
    pub async fn portal_cancel_notice(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        notice_id: i64,
    ) -> Result<Outcome<DeliveryNotice>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_SUPPLIER_MANAGE,
            )
            .await?;
        }
        delivery_portal::supplier_notice_write(
            self,
            db,
            portal,
            notice_id,
            delivery_portal::NoticeAction::Cancel,
        )
        .await
    }

    /// Stores a delivery note the supplier uploaded for its own draft notice,
    /// as a private Media asset, and keeps its id on the notice. The asset is
    /// created here, so no caller can point the notice at someone else's file.
    pub async fn portal_upload_delivery_note(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        notice_id: i64,
        filename: String,
        bytes: Vec<u8>,
    ) -> Result<Outcome<DeliveryNotice>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_SUPPLIER_MANAGE,
            )
            .await?;
        }
        delivery_portal::upload_delivery_note(self, db, portal, notice_id, filename, bytes).await
    }

    /// A signed, short-lived link to the delivery note of the supplier's own
    /// notice, or `None` when it has none.
    pub async fn portal_delivery_note_url(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
        notice_id: i64,
    ) -> Result<Option<String>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_SUPPLIER_VIEW)
            .await?;
        let party = delivery_portal::supplier(&**client, portal).await?;
        let Some(notice) =
            delivery_portal::supplier_notice(&**client, portal, &party, notice_id).await?
        else {
            return Ok(None);
        };
        match notice.delivery_note_asset_id {
            Some(id) => Ok(Some(
                self.media
                    .stream_url(&**client, portal.scope(), id)
                    .await
                    .map_err(|_| Error::Internal)?,
            )),
            None => Ok(None),
        }
    }

    // -- Forwarder portal --------------------------------------------------

    /// The notices assigned to the forwarder.
    pub async fn portal_forwarder_notices(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
        limit: i64,
    ) -> Result<Vec<DeliveryNotice>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_FORWARDER_VIEW)
            .await?;
        let party = delivery_portal::forwarder(&**client, portal).await?;
        delivery_portal::forwarder_notices(&**client, portal, &party, limit).await
    }

    /// The forwarder's own freight bills.
    pub async fn portal_forwarder_bills(
        &self,
        db: &Db,
        portal: &bilibi_tenancy::PortalScope,
        limit: i64,
    ) -> Result<Vec<FreightBill>> {
        let client = db.get().await?;
        bilibi_authz::authorize_portal(&**client, portal, contributions::PORTAL_FORWARDER_VIEW)
            .await?;
        let party = delivery_portal::forwarder(&**client, portal).await?;
        delivery_portal::forwarder_bills(&**client, portal, &party, limit).await
    }

    /// The forwarder drafts a freight bill for one of its assigned notices.
    pub async fn portal_create_freight_bill(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        input: &NewFreightBill,
    ) -> Result<Outcome<FreightBill>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_FORWARDER_MANAGE,
            )
            .await?;
        }
        delivery_portal::create_forwarder_bill(self, db, portal, input).await
    }

    /// The forwarder edits its own undecided bill.
    pub async fn portal_update_freight_bill(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        bill_id: i64,
        changes: &FreightChanges,
    ) -> Result<Outcome<FreightBill>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_FORWARDER_MANAGE,
            )
            .await?;
        }
        delivery_portal::forwarder_bill_write(
            self,
            db,
            portal,
            bill_id,
            delivery_portal::BillAction::Update(changes),
        )
        .await
    }

    /// The forwarder submits its own draft bill; staff are told.
    pub async fn portal_submit_freight_bill(
        &self,
        db: &mut Db,
        portal: &bilibi_tenancy::PortalScope,
        bill_id: i64,
    ) -> Result<Outcome<FreightBill>> {
        {
            let client = db.get().await?;
            bilibi_authz::authorize_portal(
                &**client,
                portal,
                contributions::PORTAL_FORWARDER_MANAGE,
            )
            .await?;
        }
        delivery_portal::forwarder_bill_write(
            self,
            db,
            portal,
            bill_id,
            delivery_portal::BillAction::Submit,
        )
        .await
    }

    /// Bilimbi `write/4`: the capability for the target company, then the
    /// company row locked for writing inside the mutation transaction. `None`
    /// is an archived company, already rolled back.
    pub(crate) async fn begin<'c>(
        &self,
        client: &'c mut Client,
        scope: &Scope,
        company_id: i64,
        capability: &str,
        action: &str,
    ) -> Result<Option<MutationTransaction<'c>>> {
        authorize(&*client, scope, company_id, capability).await?;
        let tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        match bilibi_company::require_writable(tx.sql(), scope, company_id, true).await {
            Ok(_) => Ok(Some(tx)),
            Err(WriteError::Archived) => {
                tx.rollback().await?;
                Ok(None)
            }
            Err(WriteError::NotFound) => Err(Error::NotFound),
            Err(WriteError::Access(error)) => Err(error),
            Err(WriteError::InUse | WriteError::Stale | WriteError::Invalid(_)) => {
                Err(Error::Internal)
            }
        }
    }
}

/// The capability in `company_id`, audited, plus Core Company's work-target
/// proof: an operating company of the tenant where the role holds the
/// capability. A desk is not required. Company 0 is `Error::NotFound`.
/// A missing grant or a trading partner is `Error::Forbidden`.
pub(crate) async fn authorize(
    client: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<()> {
    if company_id < 1 {
        return Err(Error::NotFound);
    }
    bilibi_company::authorize_work_target(client, scope, company_id, capability).await?;
    Ok(())
}

/// [`Purchasing::get_order_line`] on any client, so the port answers on the
/// caller's connection or transaction.
async fn order_line(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    line_id: i64,
) -> Result<Option<OrderLineFacts>> {
    authorize(client, scope, company_id, VIEW).await?;
    orders::line_facts(client, scope, company_id, line_id).await
}

pub(crate) async fn finish<T>(tx: MutationTransaction<'_>, outcome: &Outcome<T>) -> Result<()> {
    match outcome {
        Outcome::Saved(_) => tx.commit().await,
        Outcome::Refused(_) | Outcome::CompanyArchived => tx.rollback().await,
    }
}
