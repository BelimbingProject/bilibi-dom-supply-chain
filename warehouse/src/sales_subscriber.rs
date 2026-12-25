//! Durable Base Events subscriber for Commerce confirmed sales orders.
//!
//! Subscribes to `commerce/sales.order_confirmed` (v1 and v2) and
//! `commerce/sales.order_status_changed` (v1 and v2) without naming Commerce crates or
//! reading Commerce tables. Stages confirmed sales orders and their lines
//! idempotently by `event_id` and `event_key` so warehouse staff and agents can
//! create picking lists from open order lines.
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Error, Result};
use bilibi_events::{Event, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;
use tokio_postgres::Transaction;

pub const ORDER_CONFIRMED_EVENT: &str = "commerce/sales.order_confirmed";
pub const ORDER_STATUS_CHANGED_EVENT: &str = "commerce/sales.order_status_changed";
pub const SALES_ORDERS_SUBSCRIBER: &str = "supply_chain/warehouse.sales_orders";

inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        SALES_ORDERS_SUBSCRIBER,
        Provenance {
            module: crate::MODULE,
            source: file!(),
            line: line!(),
        },
        &Subscriber {
            events: &[
                On { event: ORDER_CONFIRMED_EVENT, versions: &[1, 2] },
                On { event: ORDER_STATUS_CHANGED_EVENT, versions: &[1, 2] },
            ],
            handler: &SalesOrdersSubscriber,
        },
    )
}

struct SalesOrdersSubscriber;

impl Subscribe for SalesOrdersSubscriber {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move { accept_event(tx, scope.tenant(), event).await })
    }
}

pub(crate) async fn accept_event(
    sql: &Transaction<'_>,
    tenant: i64,
    event: &Event,
) -> Result<Vec<Change>> {
    if event.id <= 0 || event.key.is_empty() || event.key.len() > 200 {
        return Err(Error::Invalid);
    }
    match event.name.as_str() {
        ORDER_CONFIRMED_EVENT => accept_confirmed(sql, tenant, event).await,
        ORDER_STATUS_CHANGED_EVENT => accept_status_changed(sql, tenant, event).await,
        _ => Err(Error::Invalid),
    }
}

async fn accept_confirmed(
    sql: &Transaction<'_>,
    tenant: i64,
    event: &Event,
) -> Result<Vec<Change>> {
    let payload = &event.payload;
    let company_id = req_i64(payload.get("company_id"))?;
    let sales_order_id = req_i64(payload.get("order_id"))?;
    let sales_order_number = req_str(payload.get("order_number"), 64)?;
    let revision = req_i32(payload.get("revision"))?;
    let customer_kind = opt_str(payload.get("customer_kind"), 24)?;
    let customer_id = payload
        .get("customer_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    let customer_code = opt_str(payload.get("customer_code"), 64)?;
    let part_count = req_i32(payload.get("part_count"))?;

    let lines = payload
        .get("lines")
        .and_then(Value::as_array)
        .ok_or(Error::Invalid)?;
    if lines.is_empty() {
        return Err(Error::Invalid);
    }

    bilibi_company::require_writable_in(sql, tenant, company_id, true)
        .await
        .map_err(|_| Error::Conflict)?;

    // Idempotency check by event_id / event_key.
    let seen = sql
        .query_opt(
            "SELECT id FROM supply_chain_warehouse_sales_order_lines \
             WHERE tenant_id=$1 AND (event_id=$2 OR event_key=$3) \
             LIMIT 1",
            &[&tenant, &event.id, &event.key],
        )
        .await?;
    if seen.is_some() {
        return Ok(Vec::new());
    }

    let order_row = sql
        .query_one(
            "INSERT INTO supply_chain_warehouse_sales_orders \
             (tenant_id,company_id,sales_order_id,sales_order_number,sales_order_revision,\
              status,customer_kind,customer_id,customer_code,part_count,parts_received) \
             VALUES($1,$2,$3,$4,$5,'confirmed',$6,$7,$8,$9,0) \
             ON CONFLICT (tenant_id, company_id, sales_order_id) DO UPDATE SET \
               sales_order_number = EXCLUDED.sales_order_number, \
               sales_order_revision = GREATEST(supply_chain_warehouse_sales_orders.sales_order_revision, EXCLUDED.sales_order_revision), \
               part_count = GREATEST(supply_chain_warehouse_sales_orders.part_count, EXCLUDED.part_count), \
               updated_at = now() \
             RETURNING id",
            &[
                &tenant,
                &company_id,
                &sales_order_id,
                &sales_order_number,
                &revision,
                &customer_kind,
                &customer_id,
                &customer_code,
                &part_count,
            ],
        )
        .await?;
    let wso_id: i64 = order_row.try_get(0)?;
    let mut changes = Vec::new();
    let mut inserted_any = false;

    for line in lines {
        let line_number = req_i32(line.get("line_number"))?;
        let product_id = line
            .get("product_id")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0);
        let product_code = opt_str(line.get("product_code"), 100)?;
        let description = opt_str(line.get("description"), 500)?;
        let item_ref = product_code
            .or_else(|| {
                description
                    .as_deref()
                    .map(|d| d.chars().take(100).collect::<String>())
            })
            .unwrap_or_else(|| format!("LINE-{line_number}"));
        let unit = req_str(line.get("unit"), 32)?;
        let qty = req_positive_decimal(line.get("quantity"))?;

        let lrow = sql
            .query_opt(
                "INSERT INTO supply_chain_warehouse_sales_order_lines \
                 (tenant_id,company_id,warehouse_sales_order_id,sales_order_id,line_number,\
                  event_id,event_key,product_id,item_ref,description,unit,ordered_quantity) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) \
                 ON CONFLICT DO NOTHING RETURNING id",
                &[
                    &tenant,
                    &company_id,
                    &wso_id,
                    &sales_order_id,
                    &line_number,
                    &event.id,
                    &event.key,
                    &product_id,
                    &item_ref,
                    &description,
                    &unit,
                    &qty,
                ],
            )
            .await?;
        if let Some(row) = lrow {
            inserted_any = true;
            let lid: i64 = row.try_get(0)?;
            changes.push(Change {
                kind: "warehouse_sales_order_line".into(),
                id: lid,
                old: json!({}),
                new: json!({
                    "warehouse_sales_order_id": wso_id,
                    "sales_order_id": sales_order_id,
                    "line_number": line_number,
                    "item_ref": item_ref,
                    "unit": unit,
                    "ordered_quantity": qty.to_string(),
                }),
            });
        }
    }

    if inserted_any {
        sql.execute(
            "UPDATE supply_chain_warehouse_sales_orders \
             SET parts_received = LEAST(part_count, (\
               SELECT count(*) FROM supply_chain_warehouse_sales_order_lines \
               WHERE warehouse_sales_order_id = $1\
             )::integer), updated_at = now() \
             WHERE id = $1",
            &[&wso_id],
        )
        .await?;
    }
    Ok(changes)
}

async fn accept_status_changed(
    sql: &Transaction<'_>,
    tenant: i64,
    event: &Event,
) -> Result<Vec<Change>> {
    let payload = &event.payload;
    let status = payload
        .get("order_status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if status != "cancelled" {
        return Ok(Vec::new());
    }
    let company_id = req_i64(payload.get("company_id"))?;
    let sales_order_id = req_i64(payload.get("order_id"))?;
    bilibi_company::require_writable_in(sql, tenant, company_id, true)
        .await
        .map_err(|_| Error::Conflict)?;

    let row = sql
        .query_opt(
            "UPDATE supply_chain_warehouse_sales_orders \
             SET status='cancelled', cancelled_at=COALESCE(cancelled_at, now()), updated_at=now() \
             WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3 AND status <> 'cancelled' \
             RETURNING id",
            &[&tenant, &company_id, &sales_order_id],
        )
        .await?;
    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let id: i64 = row.try_get(0)?;
    Ok(vec![Change {
        kind: "warehouse_sales_order".into(),
        id,
        old: json!({"status": "confirmed"}),
        new: json!({"status": "cancelled", "sales_order_id": sales_order_id}),
    }])
}

fn req_i64(value: Option<&Value>) -> Result<i64> {
    value
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .ok_or(Error::Invalid)
}

fn req_i32(value: Option<&Value>) -> Result<i32> {
    i32::try_from(req_i64(value)?).map_err(|_| Error::Invalid)
}

fn req_str(value: Option<&Value>, max: usize) -> Result<String> {
    let s = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control))
        .ok_or(Error::Invalid)?;
    Ok(s.to_owned())
}

fn opt_str(value: Option<&Value>, max: usize) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = v.as_str().map(str::trim).ok_or(Error::Invalid)?;
            if s.is_empty() {
                return Ok(None);
            }
            if s.chars().count() > max || s.chars().any(char::is_control) {
                return Err(Error::Invalid);
            }
            Ok(Some(s.to_owned()))
        }
    }
}

fn req_positive_decimal(value: Option<&Value>) -> Result<Decimal> {
    let raw = match value {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err(Error::Invalid),
    };
    let d = Decimal::from_str(&raw)
        .map(|v| v.normalize())
        .map_err(|_| Error::Invalid)?;
    if d <= Decimal::ZERO || d.round_dp(4) != d {
        return Err(Error::Invalid);
    }
    Ok(d)
}
