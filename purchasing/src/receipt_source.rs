//! The current facts Receiving needs to snapshot goods. A warehouse grant
//! opens only receivable orders, never the general order or agreement reads.
use crate::{authorize, orders, suppliers, OrderStatus, Purchasing, RECEIVE_ORDERS, VIEW};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use tokio_postgres::GenericClient;

pub struct ReceiptSource {
    pub id: i64,
    pub company_id: i64,
    pub order_number: i64,
    pub status: OrderStatus,
    pub opening: bool,
    pub supplier_id: i64,
    pub supplier_name: String,
    pub reference: Option<String>,
    pub currency_code: String,
    pub amendment_count: i32,
    pub updated_at: std::time::SystemTime,
    pub lines: Vec<ReceiptSourceLine>,
}

pub struct ReceiptSourceLine {
    pub id: i64,
    pub line_number: i32,
    pub description: String,
    pub external_item_ref: Option<String>,
    pub unit: String,
    pub quantity: Decimal,
    pub received_quantity: Decimal,
    pub unit_weight: Option<Decimal>,
    /// For the immutable receipt snapshot and cost allocation only.
    pub unit_price: Decimal,
}

impl Purchasing {
    pub async fn receipt_source(
        &self,
        db: &Db,
        scope: &Scope,
        id: i64,
    ) -> Result<Option<ReceiptSource>> {
        let client = db.get().await?;
        let Some(company) = orders::company_of(&**client, scope.tenant(), id).await? else {
            return Ok(None);
        };
        self.receipt_source_on(&**client, scope, company, id).await
    }

    pub async fn receipt_source_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Option<ReceiptSource>> {
        let full = bilibi_authz::companies_reaching(client, scope, &[company], &[VIEW])
            .await?
            .contains(&company);
        authorize(
            client,
            scope,
            company,
            if full { VIEW } else { RECEIVE_ORDERS },
        )
        .await?;
        let tenant = scope.tenant();
        let Some(order) = orders::header(client, tenant, company, "id", id, false).await? else {
            return Ok(None);
        };
        if !full
            && (order.opening
                || !matches!(
                    order.status,
                    OrderStatus::Sent | OrderStatus::PartiallyReceived
                ))
        {
            return Ok(None);
        }
        let supplier = suppliers::get(client, tenant, company, order.supplier_id).await?;
        let lines = orders::current_lines(client, tenant, &[id])
            .await?
            .remove(&id)
            .unwrap_or_default();
        Ok(Some(ReceiptSource {
            id,
            company_id: company,
            order_number: order.order_number,
            status: order.status,
            opening: order.opening,
            supplier_id: order.supplier_id,
            supplier_name: supplier.map(|s| s.name).unwrap_or_default(),
            reference: order.reference,
            currency_code: order.currency_code,
            amendment_count: order.amendment_count,
            updated_at: order.updated_at,
            lines: lines
                .into_iter()
                .map(|l| ReceiptSourceLine {
                    id: l.id,
                    line_number: l.line_number,
                    description: l.description,
                    external_item_ref: l.external_item_ref,
                    unit: l.unit,
                    quantity: l.quantity,
                    received_quantity: l.received_quantity,
                    unit_weight: l.unit_weight,
                    unit_price: l.unit_price,
                })
                .collect(),
        }))
    }
}
