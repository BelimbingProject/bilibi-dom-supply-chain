//! Optional read of open Commerce delivery drafts for one confirmed sales order.
//! Used only when warehouse staff explicitly match a draft while packing so
//! address and reference carry over without creating a duplicate delivery.
use crate::Warehouse;
use bilibi_database::{Error, Result};
use bilibi_ports::{on_client, PortClient, PortError};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;

pub const DELIVERY_DRAFTS_PORT: &str = "commerce/sales.delivery_drafts";

#[derive(Clone, Debug, Deserialize)]
pub struct DeliveryDraftLine {
    pub order_line_number: i32,
    pub quantity: Decimal,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeliveryDraft {
    pub id: i64,
    #[serde(default)]
    pub number: String,
    #[serde(default)]
    pub ship_to: Option<String>,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub packing_list_id: Option<i64>,
    #[serde(default)]
    pub lines: Vec<DeliveryDraftLine>,
}

impl DeliveryDraft {
    pub fn display_number(&self) -> String {
        let trimmed = self.number.trim();
        if trimmed.is_empty() {
            format!("#{}", self.id)
        } else if trimmed.starts_with('#') {
            trimmed.to_owned()
        } else {
            format!("#{trimmed}")
        }
    }

    pub fn normalized_number(&self) -> Option<String> {
        let trimmed = self.number.trim();
        if trimmed.is_empty() {
            Some(self.id.to_string())
        } else {
            Some(trimmed.chars().take(64).collect())
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum DeliveryDraftLookup {
    Unavailable,
    Available(Vec<DeliveryDraft>),
}

impl Warehouse {
    /// Lists open delivery drafts for `sales_order_id` that are not already
    /// claimed by another active packing list (ignoring `exclude_packing_id`
    /// when editing an existing draft packing list).
    pub(crate) async fn delivery_drafts_for(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        company_id: i64,
        sales_order_id: i64,
        exclude_packing_id: Option<i64>,
    ) -> Result<DeliveryDraftLookup> {
        if company_id <= 0 || sales_order_id <= 0 {
            return Ok(DeliveryDraftLookup::Available(Vec::new()));
        }
        if !self.ports.available(DELIVERY_DRAFTS_PORT) {
            return Ok(DeliveryDraftLookup::Unavailable);
        }
        let rows: Vec<DeliveryDraft> = match self
            .ports
            .call(
                client,
                scope,
                DELIVERY_DRAFTS_PORT,
                &json!({
                    "company_id": company_id,
                    "order_id": sales_order_id,
                }),
            )
            .await
        {
            Ok(rows) => rows,
            Err(PortError::Unavailable(_)) => return Ok(DeliveryDraftLookup::Unavailable),
            Err(PortError::Refused(Error::Forbidden | Error::NotFound)) => {
                return Ok(DeliveryDraftLookup::Available(Vec::new()));
            }
            Err(PortError::Refused(error)) => return Err(error),
            Err(_) => return Err(Error::Internal),
        };
        if rows.is_empty() {
            return Ok(DeliveryDraftLookup::Available(Vec::new()));
        }
        let claimed = claimed_delivery_ids(client, scope.tenant(), company_id, exclude_packing_id)
            .await?;
        let mut eligible: Vec<DeliveryDraft> = rows
            .into_iter()
            .filter(|draft| {
                draft.id > 0
                    && !claimed.contains(&draft.id)
                    && draft
                        .packing_list_id
                        .is_none_or(|pid| exclude_packing_id == Some(pid))
            })
            .collect();
        eligible.sort_by_key(|d| d.id);
        Ok(DeliveryDraftLookup::Available(eligible))
    }

    pub(crate) async fn delivery_drafts_available(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        sales_order_id: i64,
        exclude_packing_id: Option<i64>,
    ) -> Result<Vec<DeliveryDraft>> {
        let client = db.get().await?;
        crate::authorize(&**client, scope, company_id, crate::VIEW).await?;
        match self
            .delivery_drafts_for(
                (&**client).into(),
                scope,
                company_id,
                sales_order_id,
                exclude_packing_id,
            )
            .await?
        {
            DeliveryDraftLookup::Unavailable => Ok(Vec::new()),
            DeliveryDraftLookup::Available(rows) => Ok(rows),
        }
    }
}

pub(crate) async fn claimed_delivery_ids(
    client: PortClient<'_>,
    tenant: i64,
    company_id: i64,
    exclude_packing_id: Option<i64>,
) -> Result<BTreeSet<i64>> {
    let rows = on_client!(client, |c| c
        .query(
            "SELECT matched_delivery_id \
             FROM supply_chain_warehouse_packing_lists \
             WHERE tenant_id=$1 AND company_id=$2 \
               AND matched_delivery_id IS NOT NULL \
               AND status <> 'cancelled' \
               AND ($3::bigint IS NULL OR id <> $3)",
            &[&tenant, &company_id, &exclude_packing_id],
        )
        .await)?;
    let mut set = BTreeSet::new();
    for row in rows {
        let id: i64 = row.try_get(0)?;
        set.insert(id);
    }
    Ok(set)
}
