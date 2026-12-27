//! Reviewed landed cost operations shared by the Landed costs pages and AI Connect.
use super::service;
use super::support::{agent_handler, company_write, db, id, review, review_record};
use crate::landed_cost;
use crate::{
    authorize, LandedCost, LandedCostQuery, LandedCostReversal, LandedCostStatus, NewLandedCost,
    NewLandedCostCharge, MANAGE_COSTS, POST_COSTS, VIEW_COSTS,
};
use bilibi_agent_api::{json::Output, OperationClient, OperationFuture, ReadHandler, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const LIST: &str = "supply_chain.receiving.landed_cost.list";
pub(crate) const GET: &str = "supply_chain.receiving.landed_cost.get";
pub(crate) const CREATE: &str = "supply_chain.receiving.landed_cost.create";
pub(crate) const POST: &str = "supply_chain.receiving.landed_cost.post";
pub(crate) const CANCEL: &str = "supply_chain.receiving.landed_cost.cancel";
pub(crate) const REVERSE: &str = "supply_chain.receiving.landed_cost.reverse";

pub(crate) fn record_json(lc: &LandedCost) -> Value {
    json!({
        "id": lc.id,
        "landed_cost_number": lc.landed_cost_number,
        "kind": lc.kind.as_str(),
        "status": lc.status.as_str(),
        "reverses_landed_cost_id": lc.reverses_landed_cost_id,
        "reverses_landed_cost_number": lc.reverses_landed_cost_number,
        "reversed_by_landed_cost_id": lc.reversed_by_landed_cost_id,
        "reversed_by_landed_cost_number": lc.reversed_by_landed_cost_number,
        "reason": lc.reason,
        "effective_on": lc.effective_on,
        "currency_code": lc.currency_code,
        "supplier_id": lc.supplier_id,
        "reference": lc.reference,
        "notes": lc.notes,
        "total_allocated": lc.total_allocated().to_string(),
        "receipt_ids": lc.receipt_ids,
        "charges": lc.charges.iter().map(|c| json!({
            "id": c.id,
            "line_number": c.line_number,
            "description": c.description,
            "charge_type": c.charge_type,
            "supplier_id": c.supplier_id,
            "reference": c.reference,
            "currency_code": c.currency_code,
            "amount": c.amount.to_string(),
            "allocation_method": c.allocation_method.as_str(),
            "exchange_rate": c.exchange_rate.map(|r| r.to_string()),
            "rate_date": c.rate_date,
            "rate_path": c.rate_path,
            "allocated_amount": c.allocated_amount.map(|a| a.to_string()),
        })).collect::<Vec<_>>(),
        "allocations": lc.allocations.iter().map(|a| json!({
            "id": a.id,
            "charge_id": a.charge_id,
            "receipt_id": a.receipt_id,
            "receipt_line_id": a.receipt_line_id,
            "order_id": a.order_id,
            "order_line_id": a.order_line_id,
            "basis_value": a.basis_value.to_string(),
            "allocated_amount": a.allocated_amount.to_string(),
            "unit_cost_delta": a.unit_cost_delta.to_string(),
        })).collect::<Vec<_>>(),
    })
}

pub(crate) struct LandedCostList;
pub(crate) struct LandedCostGet;
pub(crate) static LANDED_COST_LIST: LandedCostList = LandedCostList;
pub(crate) static LANDED_COST_GET: LandedCostGet = LandedCostGet;

impl ReadHandler for LandedCostList {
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
            let status = match input.get("status").and_then(Value::as_str) {
                None | Some("all") | Some("") => None,
                Some(raw) => Some(
                    LandedCostStatus::parse(raw)
                        .ok_or_else(|| bilibi_agent_api::invalid("status", "is invalid"))?,
                ),
            };
            let receipt_id = input.get("receipt_id").and_then(Value::as_i64);
            let query = LandedCostQuery {
                status,
                receipt_id,
                ..LandedCostQuery::default()
            };
            let rows = if let Some(tx) = client.transaction() {
                authorize(tx, scope, company_id, VIEW_COSTS)
                    .await
                    .map_err(db)?;
                landed_cost::list(tx, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                authorize(conn, scope, company_id, VIEW_COSTS)
                    .await
                    .map_err(db)?;
                landed_cost::list(conn, scope.tenant(), company_id, query)
                    .await
                    .map_err(db)?
            };
            Ok(json!({"records": rows.iter().map(record_json).collect::<Vec<_>>()}).into())
        })
    }
}

impl ReadHandler for LandedCostGet {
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
            let landed_cost_id = id(input, "landed_cost_id")?;
            let item = if let Some(tx) = client.transaction() {
                authorize(tx, scope, company_id, VIEW_COSTS)
                    .await
                    .map_err(db)?;
                landed_cost::get(tx, scope.tenant(), company_id, landed_cost_id)
                    .await
                    .map_err(db)?
            } else {
                let conn = client.sql_client().await.map_err(db)?;
                authorize(conn, scope, company_id, VIEW_COSTS)
                    .await
                    .map_err(db)?;
                landed_cost::get(conn, scope.tenant(), company_id, landed_cost_id)
                    .await
                    .map_err(db)?
            }
            .ok_or(bilibi_agent_api::Error::NotFound)?;
            Ok(json!({"record": record_json(&item)}).into())
        })
    }
}

fn new_landed_cost(input: &Value) -> NewLandedCost {
    let effective_on = input
        .get("effective_on")
        .map(|_| bilibi_agent_api::text_field(input, "effective_on"))
        .filter(|s| !s.trim().is_empty());
    let receipt_ids = input
        .get("receipt_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect();
    let charges = input
        .get("charges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| NewLandedCostCharge {
            description: bilibi_agent_api::text_field(c, "description"),
            charge_type: bilibi_agent_api::text_field(c, "charge_type"),
            supplier_id: c["supplier_id"].as_i64(),
            reference: bilibi_agent_api::text_field(c, "reference"),
            currency_code: bilibi_agent_api::text_field(c, "currency_code"),
            amount: bilibi_agent_api::text_field(c, "amount"),
            allocation_method: bilibi_agent_api::text_field(c, "allocation_method"),
        })
        .collect();
    NewLandedCost {
        effective_on,
        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
        supplier_id: input["supplier_id"].as_i64(),
        reference: bilibi_agent_api::text_field(input, "reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        receipt_ids,
        charges,
    }
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, MANAGE_COSTS, "Save draft landed cost").await?;
    reviewed["currency_code"] = json!(bilibi_agent_api::text_field(input, "currency_code"));
    reviewed["receipt_ids"] = input["receipt_ids"].clone();
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let draft = new_landed_cost(input);
    let svc = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_COSTS,
        landed_cost::create(svc, tx, scope, company_id, &draft),
        |lc| record_json(&lc)
    )
}

async fn preview_post(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        POST_COSTS,
        "Post landed cost allocation",
        "landed_cost_id",
    )
    .await
}

async fn commit_post(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let landed_cost_id = id(input, "landed_cost_id")?;
    let svc = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        POST_COSTS,
        landed_cost::post(svc, tx, scope, company_id, landed_cost_id),
        |lc| record_json(&lc)
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        MANAGE_COSTS,
        "Cancel draft landed cost",
        "landed_cost_id",
    )
    .await
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let landed_cost_id = id(input, "landed_cost_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_COSTS,
        landed_cost::cancel(tx, scope, company_id, landed_cost_id, &reason),
        |lc| record_json(&lc)
    )
}

async fn preview_reverse(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    review_record(
        client,
        scope,
        input,
        POST_COSTS,
        "Reverse posted landed cost",
        "landed_cost_id",
    )
    .await
}

async fn commit_reverse(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let landed_cost_id = id(input, "landed_cost_id")?;
    let rev = LandedCostReversal {
        reason: bilibi_agent_api::text_field(input, "reason"),
        effective_on: None,
        notes: String::new(),
    };
    let svc = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        POST_COSTS,
        landed_cost::reverse(svc, tx, scope, company_id, landed_cost_id, &rev),
        |lc| record_json(&lc)
    )
}

agent_handler!(LandedCostCreate, preview_create, commit_create);
agent_handler!(LandedCostPost, preview_post, commit_post);
agent_handler!(LandedCostCancel, preview_cancel, commit_cancel);
agent_handler!(LandedCostReverse, preview_reverse, commit_reverse);

pub(crate) static CREATE_OP: LandedCostCreate = LandedCostCreate;
pub(crate) static POST_OP: LandedCostPost = LandedCostPost;
pub(crate) static CANCEL_OP: LandedCostCancel = LandedCostCancel;
pub(crate) static REVERSE_OP: LandedCostReverse = LandedCostReverse;

fn text() -> Value {
    json!({"type":"string"})
}

pub(crate) fn list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "status":{"type":"string","enum":["all","draft","posted","cancelled"]},
        "receipt_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","landed_cost_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "landed_cost_id":{"type":"integer","minimum":1}
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","currency_code","receipt_ids","charges"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "effective_on": text(),
        "currency_code": text(),
        "supplier_id":{"type":"integer","minimum":1},
        "reference": text(),
        "notes": text(),
        "receipt_ids":{"type":"array","items":{"type":"integer","minimum":1}},
        "charges":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["description","amount"],"properties":{
            "description": text(),
            "charge_type": text(),
            "supplier_id":{"type":"integer","minimum":1},
            "reference": text(),
            "currency_code": text(),
            "amount": text(),
            "allocation_method":{"type":"string","enum":["value","quantity","weight"]}
        }}}
    }})
}

pub(crate) fn reason_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","landed_cost_id","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "landed_cost_id":{"type":"integer","minimum":1},
        "reason": text()
    }})
}
