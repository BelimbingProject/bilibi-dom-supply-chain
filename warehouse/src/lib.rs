//! Warehouse (`supply_chain/warehouse`): two-step transfer orders (ship into
//! an in-transit location, then receive at the destination), lot traceability
//! through in-transit, short-receive close with transit variance, and outbound
//! picking lists and packing lists tied to confirmed sales orders.
//! One authorized facade over private SQL, validation, lifecycle and v1 events.
mod agent;
mod contributions;
mod delivery_drafts;
mod display_names;
mod events;
mod external_shipments;
mod fulfill;
mod history;
mod lifecycle;
mod list_page;
mod order_lookup;
mod packing_layout;
mod packing_ops;
mod packing_print;
mod packing_records;
mod picking_contributions;
mod picking_facade;
mod picking_layout;
mod picking_ops;
mod picking_print;
mod picking_records;
mod picking_types;
mod picking_validate;
mod records;
mod sales_balance;
mod sales_subscriber;
mod types;
mod validate;
mod web;

pub use contributions::{
    CAPABILITIES, CONFIGURE, DEFAULT_PICKING_LOCATION_KEY, IN_TRANSIT_LOCATION_KEY, MANAGE, PACK,
    PACKING_LIST_RECORD_KIND, PICK, PICKING_LIST_RECORD_KIND, PICKING_MANAGE, RECEIVE, SHIP,
    TRANSFER_ORDER_RECORD_KIND, VIEW,
};
pub use events::{ORDER_CLOSED, PACKING_COMPLETED, RECEIPT_RECEIVED, SHIPMENT_SHIPPED};
pub use external_shipments::*;
pub use picking_types::*;
pub use sales_subscriber::{
    ORDER_CONFIRMED_EVENT, ORDER_STATUS_CHANGED_EVENT, SALES_ORDERS_SUBSCRIBER,
};
pub use types::*;

use bilibi_company::WriteError;
use bilibi_database::{Db, Error, MutationBoundary, MutationTransaction, Result};
use bilibi_events::Events;
use bilibi_settings::Settings;
use bilibi_tenancy::{PartyProofs, ProofClient, Scope};
use std::sync::Arc;
use tokio_postgres::{Client, GenericClient};

pub const MODULE: &str = "supply_chain/warehouse";
pub const SERVICE: &str = "supply_chain/warehouse.warehouse";
pub const DEFAULT_LIMIT: i64 = 100;
pub const MAX_LIMIT: i64 = 500;

macro_rules! write {
    ($self:ident, $db:ident, $scope:ident, $company:ident, $cap:ident, $action:literal, |$tx:ident| $body:expr) => {{
        let client = $db.get_mut().await?;
        let Some(mut $tx) = $self.begin(client, $scope, $company, $cap, $action).await? else {
            return Ok(Outcome::CompanyArchived);
        };
        let result = $body.await;
        match result {
            Ok(Outcome::Saved(value)) => {
                $tx.commit().await?;
                Ok(Outcome::Saved(value))
            }
            Ok(other) => {
                $tx.rollback().await?;
                Ok(other)
            }
            Err(error) => {
                $tx.rollback().await?;
                Err(error)
            }
        }
    }};
}

pub struct Warehouse {
    ports: Arc<bilibi_ports::Ports>,
    commerce_mounted: bool,
    shipments: Option<&'static ExternalShipments>,
    mutations: Arc<MutationBoundary>,
    events: Arc<Events>,
    settings: Arc<Settings>,
    parties: Arc<PartyProofs>,
}

impl Warehouse {
    pub(crate) fn parties(&self) -> &PartyProofs {
        &self.parties
    }

    pub async fn get_in_transit_location(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Option<String>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        lifecycle::read_in_transit_location(&**c, self, scope, company_id).await
    }

    pub async fn configure_in_transit_location(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        code: Option<&str>,
    ) -> Result<Outcome<Option<String>>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.warehouse.configure_in_transit_location",
            |tx| lifecycle::configure_in_transit_location(self, &mut tx, scope, company_id, code)
        )
    }

    pub async fn list_transfer_orders(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: TransferOrderQuery,
    ) -> Result<Vec<TransferOrder>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        records::list_in(&**c, scope.tenant(), &[company_id], query).await
    }

    pub async fn list_transfer_orders_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: TransferOrderQuery,
    ) -> Result<Vec<TransferOrder>> {
        limit(query.limit)?;
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        for &company in companies {
            authorize(&**c, scope, company, VIEW).await?;
        }
        records::list_in(&**c, scope.tenant(), companies, query).await
    }

    pub async fn get_transfer_order(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Option<TransferOrder>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        if id < 1 {
            return Ok(None);
        }
        records::get(&**c, scope.tenant(), company_id, id, true).await
    }

    pub async fn get_transfer_order_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        id: i64,
    ) -> Result<Option<TransferOrder>> {
        if id < 1 {
            return Ok(None);
        }
        let c = db.get().await?;
        let Some(row) = c
            .query_opt(
                "SELECT company_id FROM supply_chain_warehouse_transfer_orders WHERE tenant_id=$1 AND id=$2",
                &[&scope.tenant(), &id],
            )
            .await?
        else {
            return Ok(None);
        };
        let company: i64 = row.try_get(0)?;
        authorize(&**c, scope, company, VIEW).await?;
        records::get(&**c, scope.tenant(), company, id, true).await
    }

    pub async fn find_transfer_order_by_number(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        transfer_number: i64,
    ) -> Result<Option<TransferOrder>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        if transfer_number < 1 {
            return Ok(None);
        }
        records::find_by_number(&**c, scope.tenant(), company_id, transfer_number).await
    }

    pub async fn list_in_transit(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: InTransitQuery,
    ) -> Result<Vec<InTransitLot>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        records::list_in_transit_in(&**c, scope.tenant(), &[company_id], &query).await
    }

    pub async fn list_in_transit_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: InTransitQuery,
    ) -> Result<Vec<InTransitLot>> {
        limit(query.limit)?;
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        for &company in companies {
            authorize(&**c, scope, company, VIEW).await?;
        }
        records::list_in_transit_in(&**c, scope.tenant(), companies, &query).await
    }

    pub async fn create_transfer_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewTransferOrder,
    ) -> Result<Outcome<TransferOrder>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE,
            "supply_chain.warehouse.create_transfer_order",
            |tx| lifecycle::create(&mut tx, scope, company_id, input)
        )
    }

    pub async fn update_transfer_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        input: &TransferOrderChanges,
    ) -> Result<Outcome<TransferOrder>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::OrderNotFound));
        }
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE,
            "supply_chain.warehouse.update_transfer_order",
            |tx| lifecycle::update(&mut tx, scope, company_id, id, input)
        )
    }

    pub async fn cancel_transfer_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        reason: &str,
    ) -> Result<Outcome<TransferOrder>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::OrderNotFound));
        }
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE,
            "supply_chain.warehouse.cancel_transfer_order",
            |tx| lifecycle::cancel(&mut tx, scope, company_id, id, reason)
        )
    }

    pub async fn ship_transfer_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        input: &NewShipment,
    ) -> Result<Outcome<TransferOrder>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::OrderNotFound));
        }
        write!(
            self,
            db,
            scope,
            company_id,
            SHIP,
            "supply_chain.warehouse.ship_transfer_order",
            |tx| fulfill::ship(self, &mut tx, scope, company_id, id, input)
        )
    }

    pub async fn receive_transfer_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        input: &NewReceipt,
    ) -> Result<Outcome<TransferOrder>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::OrderNotFound));
        }
        write!(
            self,
            db,
            scope,
            company_id,
            RECEIVE,
            "supply_chain.warehouse.receive_transfer_order",
            |tx| fulfill::receive(self, &mut tx, scope, company_id, id, input)
        )
    }

    pub async fn close_transfer_order(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        reason: &str,
    ) -> Result<Outcome<TransferOrder>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::OrderNotFound));
        }
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE,
            "supply_chain.warehouse.close_transfer_order",
            |tx| lifecycle::close(self, &mut tx, scope, company_id, id, reason)
        )
    }

    pub async fn companies_holding(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        capability: &str,
    ) -> Result<Vec<bilibi_tenancy::NamedOrganisation>> {
        let named = if scope.principal().is_some() {
            self.parties.organisations_in_scope(client, scope).await?
        } else {
            self.parties.reachable_organisations(client, scope).await?
        };
        let ids: Vec<i64> = named
            .iter()
            .map(|company| company.id.get())
            .filter(|id| *id > 0)
            .collect();
        let held = bilibi_authz::companies_holding_any(client, scope, &ids, &[capability]).await?;
        Ok(named
            .into_iter()
            .filter(|company| held.contains(&company.id.get()))
            .collect())
    }

    async fn begin<'c>(
        &self,
        client: &'c mut Client,
        scope: &Scope,
        company: i64,
        capability: &str,
        action: &'static str,
    ) -> Result<Option<MutationTransaction<'c>>> {
        let tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        authorize(tx.sql(), scope, company, capability).await?;
        match bilibi_company::require_writable(tx.sql(), scope, company, true).await {
            Ok(_) => Ok(Some(tx)),
            Err(WriteError::Archived) => {
                tx.rollback().await?;
                Ok(None)
            }
            Err(WriteError::NotFound) => {
                tx.rollback().await?;
                Err(Error::NotFound)
            }
            Err(WriteError::Access(e)) => {
                tx.rollback().await?;
                Err(e)
            }
            Err(_) => {
                tx.rollback().await?;
                Err(Error::Invalid)
            }
        }
    }
}

pub(crate) async fn authorize(
    client: &dyn ProofClient,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(client, scope, company, capability)
        .await
        .map(|_| ())
}

fn limit(value: i64) -> Result<i64> {
    if !(1..=MAX_LIMIT).contains(&value) {
        Err(Error::Invalid)
    } else {
        Ok(value)
    }
}
