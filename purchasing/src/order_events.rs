//! Durable facts around Bilimbi's order lifecycle and amendments. Publication
//! runs after the complete facade operation, never inside a low-level SQL
//! transition: receipt reversal changes lines after reopening the header.
use crate::{money, orders, GoodsReturn, Order, OrderLine, OrderStatus, Outcome};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_events::{Events, NewEvent};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

pub(crate) const APPROVED: &str = "supply_chain/purchasing.order_approved";
pub(crate) const AMENDED: &str = "supply_chain/purchasing.order_amended";
pub(crate) const STATUS_CHANGED: &str = "supply_chain/purchasing.order_status_changed";
pub(crate) const GOODS_RETURNED: &str = "supply_chain/purchasing.goods_returned";

/// Tells consumers which Core party supplies each linked order, without
/// replaying approvals, receipts or quantities.
pub(crate) async fn publish_supplier_links(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    links: &[Value],
) -> Result<()> {
    let seq: i64 = tx
        .sql()
        .query_one(
            "SELECT nextval('supply_chain_purchasing_order_snapshot_seq')",
            &[],
        )
        .await?
        .get(0);
    for link in links {
        let order = link["order_id"].as_i64().ok_or(Error::Internal)?;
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
    Ok(())
}

pub(crate) struct OrderBefore {
    status: OrderStatus,
    amendment_count: i32,
    last_event_id: Option<i64>,
    received: Vec<(i64, Decimal)>,
}

/// Read under the facade's company lock, including on caller-owned writes.
pub(crate) async fn before(
    tx: &MutationTransaction<'_>,
    company: i64,
    order_id: i64,
) -> Result<Option<OrderBefore>> {
    let Some(row) = tx
        .sql()
        .query_opt(
            "SELECT status,amendment_count FROM supply_chain_purchasing_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE",
            &[&tx.context().tenant, &company, &order_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let status = OrderStatus::parse(row.try_get(0)?).ok_or(Error::Internal)?;
    let amendment_count = row.try_get(1)?;
    let last_event_id: Option<i64> = tx
        .sql()
        .query_opt(
            "SELECT max(id) FROM supply_chain_purchasing_order_events WHERE order_id=$1",
            &[&order_id],
        )
        .await?
        .and_then(|row| row.get(0));
    let line_rows = tx
        .sql()
        .query(
            "SELECT id,received_quantity FROM supply_chain_purchasing_order_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 ORDER BY id",
            &[&tx.context().tenant, &company, &order_id],
        )
        .await?;
    let mut received = Vec::with_capacity(line_rows.len());
    for line in line_rows {
        received.push((line.try_get(0)?, line.try_get(1)?));
    }
    Ok(Some(OrderBefore {
        status,
        amendment_count,
        last_event_id,
        received,
    }))
}

pub(crate) async fn publish(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    company: i64,
    before: Option<OrderBefore>,
    outcome: &Outcome<Order>,
) -> Result<()> {
    publish_with(events, tx, company, before, outcome, None).await
}

pub(crate) async fn publish_return(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    company: i64,
    before: Option<OrderBefore>,
    goods: &GoodsReturn,
    outcome: &Outcome<Order>,
) -> Result<()> {
    publish_with(events, tx, company, before, outcome, Some(goods)).await
}

async fn publish_with(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    company: i64,
    before: Option<OrderBefore>,
    outcome: &Outcome<Order>,
    goods: Option<&GoodsReturn>,
) -> Result<()> {
    let (Some(before), Outcome::Saved(order)) = (before, outcome) else {
        return Ok(());
    };
    // Payables would take an opening order for goods received and not billed,
    // and let a bill from the previous system match again. It never hears of one.
    if order.opening {
        return Ok(());
    }
    async {
        snapshot(events, tx, company, before, order, goods.map(|g| g.id)).await?;
        if let Some(goods) = goods {
            returned_lines(events, tx, order, goods).await?;
        }
        Ok(())
    }
    .await
    // Events can refuse before mutate. Even callers that catch a publication
    // error must roll back the order and any earlier events.
    .inspect_err(|_| tx.poison())
}

/// The saved order already has the page's current lines and totals. Fetch
/// only the replaced lines and price them as in the amendment history.
async fn superseded_lines(tx: &MutationTransaction<'_>, order: &Order) -> Result<Vec<OrderLine>> {
    if order.amendment_count == 0 {
        return Ok(Vec::new());
    }
    let mut lines = tx
        .sql()
        .query(
            &format!(
                "SELECT {} FROM supply_chain_purchasing_order_lines \
                 WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 \
                 AND superseded_by_amendment_id IS NOT NULL",
                orders::LINE_COLUMNS
            ),
            &[&tx.context().tenant, &order.company_id, &order.id],
        )
        .await?
        .iter()
        .map(|row| orders::line_at(row, 0))
        .collect::<Result<Vec<_>>>()?;
    money::price_lines(&mut lines, order.minor_units);
    Ok(lines)
}

async fn snapshot(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    company: i64,
    before: OrderBefore,
    order: &Order,
    return_id: Option<i64>,
) -> Result<()> {
    let OrderBefore {
        status: from,
        amendment_count,
        last_event_id,
        received: before_received,
    } = before;
    let changed = from != order.status;
    let amended = amendment_count != order.amendment_count;
    let new_event = order.events.last().filter(|e| Some(e.id) != last_event_id);
    // Retain every generation, not just the current lines. Payables can still
    // match an old line ID and see both supersession and terminal order status.
    let superseded = superseded_lines(tx, order).await?;
    let mut retained: Vec<_> = superseded.iter().chain(&order.lines).collect();
    retained.sort_unstable_by_key(|line| line.id);
    let received_changed = !amended
        && retained
            .iter()
            .map(|line| (line.id, line.received_quantity))
            .ne(before_received);
    if !changed && !amended && !received_changed {
        return Ok(());
    }
    let history = if changed {
        let event = new_event.ok_or(Error::Internal)?;
        if event.from_status != Some(from) || event.to_status != order.status {
            return Err(Error::Internal);
        }
        Some(event.id)
    } else if amended && order.status == OrderStatus::Approved {
        new_event.map(|event| event.id)
    } else {
        None
    };
    let amendment = if amended {
        let amendment = order.amendments.last().ok_or(Error::Internal)?;
        if amendment.amendment_number != order.amendment_count {
            return Err(Error::Internal);
        }
        Some(amendment.id)
    } else {
        None
    };
    // One line per part avoids the queue's 100-member / 64-KiB bounds. An
    // empty draft can still be cancelled, and needs one empty status fact.
    let mut lines: Vec<_> = retained
        .iter()
        .map(|line| {
            json!({
                "id": line.id,
                "external_item_ref": line.external_item_ref,
                "requested_on": line.requested_on,
                "confirmed_on": line.confirmed_on,
                "quantity": line.quantity.to_string(),
                "unit_price": line.unit_price.to_string(),
                "line_total": line.line_total.to_string(),
                "tax_amount": line.tax_amount.to_string(),
                "superseded_by_amendment_id": line.superseded_by_amendment_id,
                "unit": line.unit,
                "received_quantity": line.received_quantity.to_string(),
                "already_billed_quantity": line.already_billed_quantity.to_string(),
                "currency_code": order.currency_code,
                "order_status": order.status.as_str(),
            })
        })
        .collect();
    if lines.is_empty() {
        lines.push(Value::Null);
    }
    let mut publications = Vec::new();
    if let Some(id) = history {
        if changed {
            publications.push((STATUS_CHANGED, format!("status:{id}")));
        }
        if order.status == OrderStatus::Approved {
            publications.push((APPROVED, format!("approved:{id}")));
        }
    } else if received_changed {
        let key = if let Some(id) = return_id {
            format!("return:{id}")
        } else {
            let seq: i64 = tx
                .sql()
                .query_one(
                    "SELECT nextval('supply_chain_purchasing_order_snapshot_seq')",
                    &[],
                )
                .await?
                .get(0);
            format!("received:{seq}")
        };
        publications.push((STATUS_CHANGED, key));
    }
    if let Some(id) = amendment {
        publications.push((AMENDED, format!("amendment:{id}")));
    }
    // A supplier first registered by a different module need never have
    // emitted supplier_registered. Send the immutable Core identity too.
    let supplier = order.supplier.as_ref().ok_or(Error::Internal)?;
    let subject = format!("order:{}", order.id);
    for (name, snapshot_key) in publications {
        for (index, line) in lines.iter().enumerate() {
            let line_id = line["id"].as_i64();
            let key = format!("{snapshot_key}:line:{}", line_id.unwrap_or(0));
            events.record(tx, NewEvent {
                name, subject: &subject, key: &key,
                payload: json!({
                    "company_id": company, "order_id": order.id,
                    "order_number": order.order_number, "supplier_id": order.supplier_id,
                    "supplier_party_kind": supplier.party_kind, "supplier_party_id": supplier.party_id,
                    "currency_code": order.currency_code, "order_status": order.status.as_str(),
                    "expected_on": order.expected_on,
                    "subtotal": order.subtotal.to_string(), "tax_total": order.tax_total.to_string(),
                    "total": order.total.to_string(),
                    "from_status": from.as_str(), "amendment_count": order.amendment_count,
                    "order_event_id": history, "amendment_id": amendment,
                    "snapshot_key": snapshot_key, "part_index": index + 1, "part_count": lines.len(),
                    "lines": if line_id.is_some() { vec![line] } else { vec![] },
                }),
            }).await?;
        }
    }
    Ok(())
}

/// The snapshot gives net receipts on all lines. Stock needs the quantity
/// sent back on each posted return line, in that order line's unit.
async fn returned_lines(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    order: &Order,
    goods: &GoodsReturn,
) -> Result<()> {
    let units: HashMap<_, _> = order
        .lines
        .iter()
        .map(|line| (line.id, &line.unit))
        .collect();
    let subject = format!("order:{}", order.id);
    for line in &goods.lines {
        let unit = units.get(&line.order_line_id).ok_or(Error::Internal)?;
        let key = format!("goods-returned:{}:line:{}", goods.id, line.id);
        events
            .record(
                tx,
                NewEvent {
                    name: GOODS_RETURNED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": order.company_id,
                        "order_id": order.id,
                        "order_line_id": line.order_line_id,
                        "return_id": goods.id,
                        "return_number": goods.return_number,
                        "return_line_id": line.id,
                        "quantity": line.quantity.to_string(),
                        "unit": unit,
                    }),
                },
            )
            .await?;
    }
    Ok(())
}
