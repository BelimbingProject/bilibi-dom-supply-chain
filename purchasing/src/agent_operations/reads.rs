//! The lists the Purchasing pages show, for a caller who holds view.
use super::support::{db, id};
use crate::{
    orders, prices, requests, returns, suppliers, tax_codes, GoodsReturn, Order, OrderStatus,
    RequestStatus, ReturnQuery, ReturnStatus, DEFAULT_LIMIT, MAX_LIMIT, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const SUPPLIERS: &str = "supply_chain.purchasing.supplier.list";
pub(crate) const TAX_CODES: &str = "supply_chain.purchasing.tax_code.list";
pub(crate) const REQUESTS: &str = "supply_chain.purchasing.request.list";
pub(crate) const REQUEST: &str = "supply_chain.purchasing.request.get";
pub(crate) const ORDERS: &str = "supply_chain.purchasing.order.list";
pub(crate) const ORDER: &str = "supply_chain.purchasing.order.get";
pub(crate) const PRICE_AGREEMENTS: &str = "supply_chain.purchasing.price_agreement.list";
pub(crate) const PRICE_AGREEMENT: &str = "supply_chain.purchasing.price_agreement.get";
pub(crate) const RETURNS: &str = "supply_chain.purchasing.return.list";
pub(crate) const RETURN: &str = "supply_chain.purchasing.return.get";

pub(crate) struct SupplierList;
pub(crate) struct TaxList;
pub(crate) struct RequestList;
pub(crate) struct RequestGet;
pub(crate) struct OrderList;
pub(crate) struct OrderGet;
pub(crate) struct PriceList;
pub(crate) struct PriceGet;
pub(crate) struct ReturnList;
pub(crate) struct ReturnGet;
pub(crate) static SUPPLIER_LIST: SupplierList = SupplierList;
pub(crate) static TAX_LIST: TaxList = TaxList;
pub(crate) static REQUEST_LIST: RequestList = RequestList;
pub(crate) static REQUEST_GET: RequestGet = RequestGet;
pub(crate) static ORDER_LIST: OrderList = OrderList;
pub(crate) static ORDER_GET: OrderGet = OrderGet;
pub(crate) static PRICE_LIST: PriceList = PriceList;
pub(crate) static PRICE_GET: PriceGet = PriceGet;
pub(crate) static RETURN_LIST: ReturnList = ReturnList;
pub(crate) static RETURN_GET: ReturnGet = ReturnGet;

fn company(input: &Value) -> bilibi_agent_api::Result<i64> {
    id(input, "company_id")
}

fn status_text(input: &Value) -> bilibi_agent_api::Result<Option<&str>> {
    match input.get("status") {
        None => Ok(None),
        Some(Value::String(value)) if value == "all" => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(bilibi_agent_api::invalid("status", "is invalid")),
    }
}

fn order_json(order: &Order) -> Value {
    let mut value = super::orders::order_record(order);
    if let Some(supplier) = &order.supplier {
        value["supplier_code"] = json!(supplier.code);
        value["supplier_name"] = json!(supplier.name);
    }
    value
}

fn order_detail(order: &Order) -> Value {
    let mut value = order_json(order);
    value["events"] = json!(order
        .events
        .iter()
        .map(|event| json!({
            "id": event.id,
            "from_status": event.from_status.map(OrderStatus::as_str),
            "to_status": event.to_status.as_str(),
            "actor_user_id": event.actor_user_id,
            "actor_impersonator_id": event.actor_impersonator_id,
            "reason": event.reason,
            "occurred_at": event.occurred_at,
        }))
        .collect::<Vec<_>>());
    value["amendments"] = json!(order
        .amendments
        .iter()
        .map(|amendment| json!({
            "id": amendment.id,
            "amendment_number": amendment.amendment_number,
            "reason": amendment.reason,
            "amended_by_user_id": amendment.amended_by_user_id,
            "amended_by_impersonator_id": amendment.amended_by_impersonator_id,
            "occurred_at": amendment.occurred_at,
            "superseded_line_ids": amendment.superseded_line_ids,
            "lines": amendment.lines.iter().map(|line| orders::line_json(order.id, line)).collect::<Vec<_>>(),
        }))
        .collect::<Vec<_>>());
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
            crate::authorize(client, scope, company_id, VIEW)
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
            Ok(json!({"records": rows.iter().map(super::suppliers::supplier_record).collect::<Vec<_>>()}).into())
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
            crate::authorize(client, scope, company_id, VIEW)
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
            crate::authorize(client, scope, company_id, crate::VIEW_REQUESTS)
                .await
                .map_err(db)?;
            let browse = list_browse(input)?;
            let page = match connection(client).await? {
                Client::Tx(tx) => {
                    crate::browse::browse_requests(tx, scope, &[company_id], status, &browse).await
                }
                Client::Pool(sql) => {
                    crate::browse::browse_requests(sql, scope, &[company_id], status, &browse).await
                }
            }
            .map_err(db)?;
            let records: Vec<_> = page.rows.iter().map(super::requests::request_row).collect();
            Ok(json!({"records": records, "total": page.total}).into())
        })
    }
}

impl ReadHandler for RequestGet {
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
            let request_id = id(input, "request_id")?;
            crate::authorize(client, scope, company_id, crate::VIEW_REQUESTS)
                .await
                .map_err(db)?;
            let request = match connection(client).await? {
                Client::Tx(tx) => requests::get(tx, scope, company_id, request_id).await,
                Client::Pool(sql) => requests::get(sql, scope, company_id, request_id).await,
            }
            .map_err(db)?
            .ok_or(bilibi_agent_api::Error::NotFound)?;
            Ok(json!({"record": super::requests::request_record(request)}).into())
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
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let browse = list_browse(input)?;
            let filter = if input["overdue"].as_bool() == Some(true) {
                orders::DeliveryFilter::Overdue
            } else {
                orders::DeliveryFilter::All
            };
            let page = match connection(client).await? {
                Client::Tx(tx) => {
                    orders::browse(tx, scope, &[company_id], status, filter, &browse).await
                }
                Client::Pool(sql) => {
                    orders::browse(sql, scope, &[company_id], status, filter, &browse).await
                }
            }
            .map_err(db)?;
            let records: Vec<_> = page
                .rows
                .iter()
                .map(|row| {
                    let mut value = order_json(&row.order);
                    value["next_due"] = json!(row.next_due);
                    value["distinct_dates"] = json!(row.distinct_dates);
                    value["missing_dates"] = json!(row.missing_dates);
                    value["overdue_lines"] = json!(row.overdue_lines);
                    value
                })
                .collect();
            Ok(json!({"records": records, "total":page.total}).into())
        })
    }
}

impl ReadHandler for OrderGet {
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
            let order_id = id(input, "order_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let held = connection(client).await?;
            let row = match held {
                Client::Tx(tx) => orders::get(tx, scope, company_id, order_id)
                    .await
                    .map_err(db)?,
                Client::Pool(sql) => orders::get(sql, scope, company_id, order_id)
                    .await
                    .map_err(db)?,
            };
            let Some(row) = row else {
                return Err(bilibi_agent_api::Error::NotFound);
            };
            let mut record = order_detail(&row);
            if row.status == crate::OrderStatus::Approved {
                let last = match held {
                    Client::Tx(tx) => crate::order_email::last(tx, scope.tenant(), &row).await,
                    Client::Pool(sql) => crate::order_email::last(sql, scope.tenant(), &row).await,
                }
                .map_err(db)?;
                record["email_status"] = json!(last.label());
            }
            Ok(json!({"record":record}).into())
        })
    }
}

fn list_browse(input: &Value) -> bilibi_agent_api::Result<crate::ListBrowse> {
    let sort = input["sort"].as_str().unwrap_or("number");
    Ok(crate::ListBrowse {
        sort: sort.to_owned(),
        descending: input["descending"].as_bool().unwrap_or(sort != "next_due"),
        search: bilibi_agent_api::text_field(input, "search"),
        limit: limit_of(input)?,
        offset: input["offset"].as_i64().unwrap_or_default(),
    })
}

fn limit_of(input: &Value) -> bilibi_agent_api::Result<i64> {
    match input.get("limit") {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(value) => value
            .as_i64()
            .filter(|limit| (1..=MAX_LIMIT).contains(limit))
            .ok_or_else(|| bilibi_agent_api::invalid("limit", "is invalid")),
    }
}

fn supplier_filter(input: &Value) -> bilibi_agent_api::Result<Option<i64>> {
    match input.get("supplier_id") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or_else(|| bilibi_agent_api::invalid("supplier_id", "is invalid")),
    }
}

fn return_record(goods: &GoodsReturn) -> Value {
    let mut value = returns::to_json(goods);
    value["lines"] = json!(goods
        .lines
        .iter()
        .map(|line| json!({
            "id": line.id,
            "order_line_id": line.order_line_id,
            "description": line.description,
            "quantity": line.quantity.to_string(),
            "unit_price": line.unit_price.to_string(),
        }))
        .collect::<Vec<_>>());
    value
}

async fn connection<'a>(client: &'a dyn OperationClient) -> bilibi_agent_api::Result<Client<'a>> {
    if let Some(tx) = client.transaction() {
        Ok(Client::Tx(tx))
    } else {
        Ok(Client::Pool(client.sql_client().await.map_err(db)?))
    }
}

enum Client<'a> {
    Tx(&'a tokio_postgres::Transaction<'a>),
    Pool(&'a tokio_postgres::Client),
}

impl ReadHandler for PriceList {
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
            let supplier_id = supplier_filter(input)?;
            let limit = limit_of(input)?;
            let after = match input.get("after_id") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_i64()
                        .filter(|id| *id > 0)
                        .ok_or_else(|| bilibi_agent_api::invalid("after_id", "is invalid"))?,
                ),
            };
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let held = connection(client).await?;
            let rows = match held {
                Client::Tx(tx) => {
                    prices::list(tx, scope.tenant(), company_id, supplier_id, after, limit)
                        .await
                        .map_err(db)?
                }
                Client::Pool(sql) => {
                    prices::list(sql, scope.tenant(), company_id, supplier_id, after, limit)
                        .await
                        .map_err(db)?
                }
            };
            Ok(json!({"records": rows.iter().map(prices::to_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for PriceGet {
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
            let id = id(input, "price_agreement_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let held = connection(client).await?;
            let row = match held {
                Client::Tx(tx) => prices::get(tx, scope.tenant(), company_id, id)
                    .await
                    .map_err(db)?,
                Client::Pool(sql) => prices::get(sql, scope.tenant(), company_id, id)
                    .await
                    .map_err(db)?,
            };
            let Some(row) = row else {
                return Err(bilibi_agent_api::Error::NotFound);
            };
            Ok(json!({"record": prices::to_json(&row)}).into())
        })
    }
}

impl ReadHandler for ReturnList {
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
                    ReturnStatus::parse(value)
                        .ok_or_else(|| bilibi_agent_api::invalid("status", "is invalid"))?,
                ),
            };
            let order_id = match input.get("order_id") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_i64()
                        .filter(|id| *id > 0)
                        .ok_or_else(|| bilibi_agent_api::invalid("order_id", "is invalid"))?,
                ),
            };
            let query = ReturnQuery {
                status,
                order_id,
                limit: limit_of(input)?,
            };
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let held = connection(client).await?;
            let rows = match held {
                Client::Tx(tx) => returns::list(tx, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?,
                Client::Pool(sql) => returns::list(sql, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?,
            };
            Ok(json!({"records": rows.iter().map(return_record).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for ReturnGet {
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
            let return_id = id(input, "return_id")?;
            crate::authorize(client, scope, company_id, VIEW)
                .await
                .map_err(db)?;
            let held = connection(client).await?;
            let row = match held {
                Client::Tx(tx) => returns::get(tx, scope.tenant(), company_id, return_id)
                    .await
                    .map_err(db)?,
                Client::Pool(sql) => returns::get(sql, scope.tenant(), company_id, return_id)
                    .await
                    .map_err(db)?,
            };
            let Some(row) = row else {
                return Err(bilibi_agent_api::Error::NotFound);
            };
            Ok(json!({"record": return_record(&row)}).into())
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
        "search":{"type":"string","maxLength":80,"description":"Request number, title, category or line description."},
        "sort":{"type":"string","enum":["number","title","lines","needed_by","status"]},
        "descending":{"type":"boolean","description":"Defaults to true."},
        "limit":{"type":"integer","minimum":1,"maximum":100,"description":"Defaults to 100."},
        "offset":{"type":"integer","minimum":0,"maximum":100000000,"description":"Number of matches to skip. Start at zero."},
        "status":{"type":"string","enum":["all","draft","submitted","approved","rejected","cancelled"]}
    }})
}

pub(crate) fn request_get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn price_list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "limit":{"type":"integer","minimum":1,"maximum":500},
        "after_id":{"type":"integer","minimum":1,"description":"The last record id of the previous page. Omit for the first page."}
    }})
}

pub(crate) fn price_get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","price_agreement_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "price_agreement_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn return_list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1},
        "status":{"type":"string","description":"draft, submitted, posted or cancelled. Omit or all for every status."},
        "limit":{"type":"integer","minimum":1,"maximum":500}
    }})
}

pub(crate) fn return_get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","return_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "return_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn order_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "search":{"type":"string","maxLength":80},
        "sort":{"type":"string","enum":["number","next_due","expected","reference","supplier","lines","total","status"]},
        "descending":{"type":"boolean","description":"Defaults to true except for next_due."},
        "overdue":{"type":"boolean","description":"Only sent or partially received orders with a line due before today in this company."},
        "limit":{"type":"integer","minimum":1,"maximum":100},
        "offset":{"type":"integer","minimum":0,"maximum":100000000},
        "status":{"type":"string","description":"draft, submitted, approved, sent, partially_received, closed or cancelled. Omit or all for every status."}
    }})
}

pub(crate) fn order_get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1}
    }})
}
