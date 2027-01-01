//! Fixture `commerce/sales.delivery_drafts` port provider for the
//! `bay-followups` walkthrough executable only.
use bilibi_database::{Error, Result};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_ports::{on_client, Port, PortClient, PortFuture, PortProvider, PORTS};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

struct Request {
    company_id: i64,
    order_id: i64,
}

fn parse_request(body: Value) -> Result<Request> {
    let Some(obj) = body.as_object() else {
        return Err(Error::Invalid);
    };
    if obj.len() != 2 {
        return Err(Error::Invalid);
    }
    let Some(company_id) = obj.get("company_id").and_then(Value::as_i64) else {
        return Err(Error::Invalid);
    };
    let Some(order_id) = obj.get("order_id").and_then(Value::as_i64) else {
        return Err(Error::Invalid);
    };
    Ok(Request {
        company_id,
        order_id,
    })
}

struct DeliveryDraftsFixture;

impl PortProvider for DeliveryDraftsFixture {
    fn call<'a>(&'a self, client: PortClient<'a>, scope: &'a Scope, body: Value) -> PortFuture<'a> {
        Box::pin(async move {
            let query = parse_request(body)?;
            on_client!(client, |c| read(c, scope, query).await)
        })
    }
}

async fn read(c: &(impl GenericClient + Sync), scope: &Scope, query: Request) -> Result<Value> {
    if query.company_id <= 0 || query.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let mut allowed = false;
    for key in [
        "supply-chain.warehouse.view",
        "supply-chain.warehouse.picking.manage",
        "supply-chain.warehouse.packing.pack",
    ] {
        match bilibi_company::authorize_work_target(c, scope, query.company_id, key).await {
            Ok(_) => {
                allowed = true;
                break;
            }
            Err(Error::Forbidden) => (),
            Err(err) => return Err(err),
        }
    }
    if !allowed {
        return Err(Error::Forbidden);
    }
    let rows = c
        .query(
            "SELECT d.id, d.number::text, d.facts->>'ship_to', d.facts->>'reference', \
                    (d.facts->>'packing_list_id')::bigint, d.facts->'lines' \
             FROM commerce_sales_documents d \
             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.kind='delivery' \
               AND d.status='draft' \
               AND (d.facts->>'order_id')::bigint=$3 \
             ORDER BY d.id ASC",
            &[&scope.tenant(), &query.company_id, &query.order_id],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let lines_val: Value = row.try_get(5)?;
        let lines: Vec<Value> = lines_val
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| {
                Some(json!({
                    "order_line_number": l.get("order_line_number")?.as_i64()?,
                    "quantity": l.get("quantity")?.as_str()?
                }))
            })
            .collect();
        out.push(json!({
            "id": row.try_get::<_, i64>(0)?,
            "number": row.try_get::<_, String>(1)?,
            "ship_to": row.try_get::<_, Option<String>>(2)?,
            "reference": row.try_get::<_, Option<String>>(3)?,
            "packing_list_id": row.try_get::<_, Option<i64>>(4)?,
            "lines": lines,
        }));
    }
    Ok(Value::Array(out))
}

inventory::submit! {
    Contribution::new(
        PORTS,
        "commerce/sales.delivery_drafts",
        Provenance {
            module: "commerce/sales",
            source: file!(),
            line: line!(),
        },
        &Port {
            provider: &DeliveryDraftsFixture,
        },
    )
}
