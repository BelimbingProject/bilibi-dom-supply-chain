//! The goods-receipt list and tolerance the Receiving pages show.
use super::support::{db, id};
use crate::{records, ReceiptQuery, ReceiptStatus, DEFAULT_LIMIT, VIEW};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const RECEIPTS: &str = "supply_chain.receiving.receipt.list";
pub(crate) const SETTINGS: &str = "supply_chain.receiving.settings.get";

pub(crate) struct ReceiptList;
pub(crate) struct SettingsRead;
pub(crate) static RECEIPT_LIST: ReceiptList = ReceiptList;
pub(crate) static SETTINGS_READ: SettingsRead = SettingsRead;

fn status_text(input: &Value) -> bilibi_agent_api::Result<Option<&str>> {
    match input.get("status") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() || value == "all" => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(bilibi_agent_api::invalid("status", "is invalid")),
    }
}

fn receipt_json(receipt: &crate::Receipt) -> Value {
    let mut value = records::header_json(receipt);
    value["lines"] = json!(receipt
        .lines
        .iter()
        .map(records::line_json)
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
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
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
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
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
            Ok(json!({
                "over_receipt_tolerance_percent": settings.over_receipt_tolerance_percent.to_string(),
            })
            .into())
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
