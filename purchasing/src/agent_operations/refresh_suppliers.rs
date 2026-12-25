//! Repair links after event retention without replaying receipts, approvals
//! or old quantities. Only Purchasing may assert which party owns an order.
use super::support::{archived, db, id, review};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_events::NewEvent;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(super) fn schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "after":{"type":"integer","minimum":0,"description":"Continue after this order ID."}
    }})
}

async fn page(c: &dyn OperationClient, tenant: i64, company: i64, input: &Value) -> Result<Value> {
    let after = input["after"].as_i64().unwrap_or(0);
    let rows = c
        .query(
            "SELECT jsonb_build_object('company_id',o.company_id,'order_id',o.id,
                'supplier_id',s.id,'party_kind',s.party_kind,'party_id',s.party_id,
                'code',s.code,'name',s.name)
         FROM supply_chain_purchasing_orders o
         JOIN supply_chain_purchasing_suppliers s
           ON s.tenant_id=o.tenant_id AND s.company_id=o.company_id AND s.id=o.supplier_id
         WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id>$3 AND NOT o.opening
           AND o.status<>'draft'
         ORDER BY o.id LIMIT 101",
            &[&tenant, &company, &after],
        )
        .await?;
    let mut links = Vec::new();
    let mut unlinked = Vec::new();
    for row in rows.iter().take(100) {
        let link: Value = row.get(0);
        if link["party_id"].is_null() {
            unlinked.push(link["order_id"].clone());
        } else {
            links.push(link);
        }
    }
    let next = (rows.len() > 100).then(|| rows[99].get::<_, Value>(0)["order_id"].clone());
    Ok(json!({"links":links, "unlinked_order_ids":unlinked, "next_after":next}))
}

async fn preview(c: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    let mut result = review(c, scope, input, crate::CONFIGURE, "Refresh order suppliers").await?;
    result["orders"] = page(c, scope.tenant(), id(input, "company_id")?, input).await?;
    Ok(result)
}

async fn commit(tx: &mut MutationTransaction<'_>, scope: &Scope, input: &Value) -> Result<Output> {
    let company = id(input, "company_id")?;
    if !super::guard::open(tx, scope, company, crate::CONFIGURE)
        .await
        .map_err(db)?
    {
        return Err(archived());
    }
    let result = page(tx.sql(), scope.tenant(), company, input).await?;
    let events = super::events()?;
    let seq: i64 = tx
        .sql()
        .query_one(
            "SELECT nextval('supply_chain_purchasing_order_snapshot_seq')",
            &[],
        )
        .await
        .map_err(bilibi_database::Error::from)?
        .get(0);
    for link in result["links"]
        .as_array()
        .ok_or(bilibi_database::Error::Internal)?
    {
        let order = id(link, "order_id")?;
        events
            .record(
                tx,
                NewEvent {
                    name: crate::party_sync::SUPPLIER_REGISTERED,
                    subject: &format!("order:{order}"),
                    key: &format!("order-supplier:{seq}:{order}"),
                    payload: link.clone(),
                },
            )
            .await?;
    }
    Ok(json!({"record":result}).into())
}

crate::agent_handler!(Refresh, preview, commit);
