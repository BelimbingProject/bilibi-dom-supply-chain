//! The lists the Purchasing pages show, for a caller who holds view.
use super::support::{db, id};
use crate::{
    orders, requests, suppliers, tax_codes, Order, OrderQuery, OrderStatus, Request, RequestQuery,
    RequestStatus, DEFAULT_LIMIT, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const SUPPLIERS: &str = "supply_chain.purchasing.supplier.list";
pub(crate) const TAX_CODES: &str = "supply_chain.purchasing.tax_code.list";
pub(crate) const REQUESTS: &str = "supply_chain.purchasing.request.list";
pub(crate) const ORDERS: &str = "supply_chain.purchasing.order.list";

pub(crate) struct SupplierList;
pub(crate) struct TaxList;
pub(crate) struct RequestList;
pub(crate) struct OrderList;
pub(crate) static SUPPLIER_LIST: SupplierList = SupplierList;
pub(crate) static TAX_LIST: TaxList = TaxList;
pub(crate) static REQUEST_LIST: RequestList = RequestList;
pub(crate) static ORDER_LIST: OrderList = OrderList;

fn company(input: &Value) -> bilibi_agent_api::Result<i64> {
    id(input, "company_id")
}

fn status_text(input: &Value) -> bilibi_agent_api::Result<Option<&str>> {
    match input.get("status") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() || value == "all" => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(bilibi_agent_api::invalid("status", "is invalid")),
    }
}

fn request_json(request: &Request) -> Value {
    let mut value = requests::to_json(request);
    value["lines"] = json!(request
        .lines
        .iter()
        .map(|line| requests::line_json(request.id, line))
        .collect::<Vec<_>>());
    value
}

fn order_json(order: &Order) -> Value {
    let mut value = orders::to_json(order);
    value["lines"] = json!(order
        .lines
        .iter()
        .map(|line| orders::line_json(order.id, line))
        .collect::<Vec<_>>());
    value["subtotal"] = json!(order.subtotal.to_string());
    value["tax_total"] = json!(order.tax_total.to_string());
    value["total"] = json!(order.total.to_string());
    if let Some(supplier) = &order.supplier {
        value["supplier_code"] = json!(supplier.code);
        value["supplier_name"] = json!(supplier.name);
    }
    value
}

impl ReadHandler for SupplierList {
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
            let company_id = company(input)?;
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let active_only = input["active_only"].as_bool().unwrap_or(false);
            let rows = if let Some(tx) = client.transaction() {
                suppliers::list(tx, scope.tenant(), company_id, active_only)
                    .await
                    .map_err(db)?
            } else {
                let connection = client.sql_client().await.map_err(db)?;
                suppliers::list(connection, scope.tenant(), company_id, active_only)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(suppliers::to_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for TaxList {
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
            let company_id = company(input)?;
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let active_only = input["active_only"].as_bool().unwrap_or(false);
            let rows = if let Some(tx) = client.transaction() {
                tax_codes::list(tx, scope.tenant(), company_id, active_only)
                    .await
                    .map_err(db)?
            } else {
                let connection = client.sql_client().await.map_err(db)?;
                tax_codes::list(connection, scope.tenant(), company_id, active_only)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(tax_codes::to_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for RequestList {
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
            let company_id = company(input)?;
            let status = match status_text(input)? {
                None => None,
                Some(value) => Some(
                    RequestStatus::parse(value)
                        .ok_or_else(|| bilibi_agent_api::invalid("status", "is invalid"))?,
                ),
            };
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let query = RequestQuery {
                status,
                limit: DEFAULT_LIMIT,
            };
            let rows = if let Some(tx) = client.transaction() {
                requests::list(tx, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            } else {
                let connection = client.sql_client().await.map_err(db)?;
                requests::list(connection, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(request_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for OrderList {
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
            let company_id = company(input)?;
            let status = match status_text(input)? {
                None => None,
                Some(value) => Some(
                    OrderStatus::parse(value)
                        .ok_or_else(|| bilibi_agent_api::invalid("status", "is invalid"))?,
                ),
            };
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let query = OrderQuery {
                status,
                ..OrderQuery::default()
            };
            let rows = if let Some(tx) = client.transaction() {
                orders::list(tx, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            } else {
                let connection = client.sql_client().await.map_err(db)?;
                orders::list(connection, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(order_json).collect::<Vec<_>>()}).into())
        })
    }
}

pub(crate) fn company_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "active_only":{"type":"boolean","description":"True keeps active rows, as the order and request forms do. Omit to list every row, as the Suppliers page does."}
    }})
}

pub(crate) fn request_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "status":{"type":"string","description":"draft, submitted, approved, rejected or cancelled. Omit or all for every status."}
    }})
}

pub(crate) fn order_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "status":{"type":"string","description":"draft, submitted, approved, sent, partially_received, closed or cancelled. Omit or all for every status."}
    }})
}
