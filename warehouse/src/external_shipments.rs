//! Optional read-only comparison for Confirmed sales orders. These records
//! deliberately never enter the order subscriber or the picking commands.
use crate::{authorize, Warehouse, MODULE, VIEW};
use bilibi_database::{Error, Result};
use bilibi_module_registry::{Consumer, RegistryError};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use std::{future::Future, pin::Pin, time::SystemTime};
use tokio_postgres::Client;

pub const EXTERNAL_SHIPMENTS: &str = "supply_chain/warehouse.external_shipments";

pub struct ExternalShipments {
    pub provider: &'static dyn ExternalShipmentProvider,
}

inventory::submit! {
    Consumer::new::<ExternalShipments>(EXTERNAL_SHIPMENTS, MODULE, |entries| {
        if entries.len() > 1 {
            return Err(RegistryError::Contribution(format!(
                "Only one provider can contribute to {EXTERNAL_SHIPMENTS}"
            )));
        }
        Ok(())
    })
}

#[derive(Clone, Copy, Debug)]
pub struct ExternalShipmentQuery<'a> {
    pub company_id: i64,
    pub search: &'a str,
    /// One-based. Return the matching count even for an out-of-range page.
    pub page: u64,
    pub page_size: u64,
}

pub type ExternalShipmentFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ExternalShipmentPage>>> + Send + 'a>>;

/// Recheck Warehouse VIEW and company work access on the supplied client,
/// plus any provider restrictions. Scope all reads to the caller's tenant
/// and the requested company. Return None when hidden from this reader.
pub trait ExternalShipmentProvider: Send + Sync {
    fn read<'a>(
        &'a self,
        client: &'a Client,
        scope: &'a Scope,
        query: ExternalShipmentQuery<'a>,
    ) -> ExternalShipmentFuture<'a>;
}

#[derive(Debug, Default)]
pub struct ExternalShipmentPage {
    pub total: u64,
    pub warning: Option<ShipmentWarning>,
    pub orders: Vec<ExternalShipment>,
}

/// No provider diagnostics or private source details reach the reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShipmentWarning {
    Unavailable,
    Stale,
    Incomplete,
}

#[derive(Debug)]
pub struct ExternalShipment {
    pub number: String,
    pub customer_po: Option<String>,
    pub customer: String,
    /// For comparison only. Never a picking target.
    pub linked_order_key: Option<String>,
    pub read_at: SystemTime,
    pub compared_at: Option<SystemTime>,
    pub state: String,
    pub shipping_instruction: String,
    pub lines: Vec<ExternalShipmentLine>,
}

#[derive(Debug)]
pub struct ExternalShipmentLine {
    pub number: i32,
    pub item: String,
    pub unit: String,
    pub ordered: Decimal,
    pub remaining: Decimal,
    pub posted_slips: Vec<PostedSlip>,
}

#[derive(Debug)]
pub struct PostedSlip {
    pub number: String,
    pub quantity: Decimal,
}

impl Warehouse {
    pub(crate) async fn external_shipments(
        &self,
        client: &Client,
        scope: &Scope,
        query: ExternalShipmentQuery<'_>,
    ) -> Result<Option<ExternalShipmentPage>> {
        let Some(reader) = self.shipments else {
            return Ok(None);
        };
        authorize(client, scope, query.company_id, VIEW).await?;
        match reader.provider.read(client, scope, query).await {
            Ok(page) => Ok(page),
            Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => Ok(None),
            Err(_) => Ok(Some(ExternalShipmentPage {
                warning: Some(ShipmentWarning::Unavailable),
                ..Default::default()
            })),
        }
    }
}
