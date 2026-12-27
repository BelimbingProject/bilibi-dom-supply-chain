//! The goods-receipt list and tolerance the Receiving pages show.
use super::support::{db, id};
use crate::{
    records, Receipt, ReceiptQuery, ReceiptStatus, Settings, CONFIGURE, DEFAULT_LIMIT, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const RECEIPTS: &str = "supply_chain.receiving.receipt.list";
pub(crate) const RECEIPT: &str = "supply_chain.receiving.receipt.get";
pub(crate) const SETTINGS: &str = "supply_chain.receiving.settings.get";

pub(crate) struct ReceiptList;
pub(crate) struct ReceiptRead;
pub(crate) struct SettingsRead;
pub(crate) static RECEIPT_LIST: ReceiptList = ReceiptList;
pub(crate) static RECEIPT_READ: ReceiptRead = ReceiptRead;
pub(crate) static SETTINGS_READ: SettingsRead = SettingsRead;

fn status_text(input: &Value) -> bilibi_agent_api::Result<Option<&str>> {
    match input.get("status") {
        None => Ok(None),
        Some(Value::String(value)) if value == "all" => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(bilibi_agent_api::invalid("status", "is invalid")),
    }
}

pub(super) fn receipt_json(receipt: &Receipt) -> Value {
    let mut value = records::header_json(receipt);
    value["lines"] = json!(receipt
        .lines
        .iter()
        .map(|line| {
            // The audit and event snapshot retains the real acquisition cost.
            // A receipt operation only reports the physical goods.
            let mut value = records::line_json(line);
            value
                .as_object_mut()
                .expect("receipt line")
                .remove("unit_price");
            value
        })
        .collect::<Vec<_>>());
    value
}

impl ReadHandler for ReceiptList {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            let status = match status_text(input)? {
                None => None,
                Some(value) => Some(
                    ReceiptStatus::parse(value)
                        .ok_or_else(|| bilibi_agent_api::invalid("status", "is invalid"))?,
                ),
            };
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let query = ReceiptQuery {
                status,
                limit: DEFAULT_LIMIT,
                ..ReceiptQuery::default()
            };
            let rows = if let Some(tx) = client.transaction() {
                records::list(tx, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            } else {
                let connection = client.sql_client().await.map_err(db)?;
                records::list(connection, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(receipt_json).collect::<Vec<_>>()}).into())
        })
    }
}

async fn receipt_detail(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
) -> bilibi_agent_api::Result<Value> {
    let receipt = records::get(client, scope.tenant(), company, id, true)
        .await
        .map_err(db)?
        .ok_or(bilibi_agent_api::Error::NotFound)?;
    let mut value = receipt_json(&receipt);
    value["reverses_receipt_number"] = json!(receipt.reverses_receipt_number);
    value["reversed_by_receipt_id"] = json!(receipt.reversed_by_receipt_id);
    value["reversed_by_receipt_number"] = json!(receipt.reversed_by_receipt_number);
    value["events"] = json!(receipt
        .events
        .iter()
        .map(|event| json!({
            "id": event.id,
            "from_status": event.from_status.map(ReceiptStatus::as_str),
            "to_status": event.to_status.as_str(),
            "actor_user_id": event.actor_user_id,
            "actor_impersonator_id": event.actor_impersonator_id,
            "reason": event.reason,
            "occurred_at": event.occurred_at,
        }))
        .collect::<Vec<_>>());
    if receipt.status == ReceiptStatus::Draft {
        match super::service()?
            .purchasing
            .receipt_source_on(client, scope, company, receipt.order_id)
            .await
        {
            Ok(Some(order)) => {
                value["posting_revision"] = json!(super::writes::post_revision(
                    client,
                    scope.tenant(),
                    company,
                    &receipt,
                    &order
                )
                .await
                .map_err(db)?)
            }
            Ok(None)
            | Err(bilibi_database::Error::Forbidden | bilibi_database::Error::NotFound) => {}
            Err(error) => return Err(db(error)),
        }
    }
    Ok(json!({"record": value}))
}

impl ReadHandler for ReceiptRead {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = id(input, "company_id")?;
            let receipt = id(input, "receipt_id")?;
            crate::authorize(client, scope, company, VIEW)
                .await
                .map_err(db)?;
            let record = if let Some(tx) = client.transaction() {
                receipt_detail(tx, scope, company, receipt).await?
            } else {
                receipt_detail(
                    client.sql_client().await.map_err(db)?,
                    scope,
                    company,
                    receipt,
                )
                .await?
            };
            Ok(record.into())
        })
    }
}

pub(super) fn settings_record(settings: Settings) -> Value {
    json!({
        "over_receipt_tolerance_percent": settings.over_receipt_tolerance_percent.to_string(),
        "set_by_user_id": settings.set_by_user_id,
    })
}

impl ReadHandler for SettingsRead {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            crate::authorize(client, scope, company_id, CONFIGURE)
                .await
                .map_err(db)?;
            let settings = if let Some(tx) = client.transaction() {
                records::settings(tx, scope.tenant(), company_id)
                    .await
                    .map_err(db)?
            } else {
                let connection = client.sql_client().await.map_err(db)?;
                records::settings(connection, scope.tenant(), company_id)
                    .await
                    .map_err(db)?
            };
            Ok(settings_record(settings).into())
        })
    }
}

pub(crate) fn list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "status":{"type":"string","description":"draft, posted or cancelled. Omit or all for every status."}
    }})
}

pub(crate) fn settings_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn receipt_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","receipt_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "receipt_id":{"type":"integer","minimum":1}
    }})
}
