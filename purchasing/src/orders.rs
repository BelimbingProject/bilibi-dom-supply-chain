//! Purchase orders: the tables' SQL, the reads, and the pieces every order
//! write shares (Bilimbi's `OrderLine` changeset rules, the history row, a
//! status transition). The writes themselves are in `order_lifecycle` and
//! `order_changes`. The database numbers the orders and amendments without
//! gaps, freezes an order once it leaves draft except through a transition,
//! an amendment or a receipt, and refuses a commit without the history or
//! amendment row (migration 002). Private to the facade.
use crate::{
    money, suppliers, AllocationMethod, Amendment, Order, OrderCharge, OrderEvent, OrderLine,
    OrderLineFacts, OrderLineReceived, OrderQuery, OrderReceiptState, OrderStatus, Outcome,
    Refusal, Supplier,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

// Keep ORDER_COLUMNS in supplier_order aligned with COLUMNS.
pub(crate) const COLUMNS: &str = "id,company_id,order_number,status,purchase_request_id,supplier_id,currency_code,reference,notes,to_char(expected_on,'YYYY-MM-DD'),amendment_count,created_by_user_id,created_by_impersonator_id,submitted_by_user_id,submitted_at,approved_by_user_id,approved_at,sent_at,closed_at,cancelled_at,inserted_at,updated_at,custom_fields,opening,opening_reference,version,approval_request_id,approval_pending,deliver_to,confirmation_requested";
pub(crate) const LINE_COLUMNS: &str = "id,line_number,description,external_item_ref,quantity,unit,unit_price,tax_code_id,tax_rate,received_quantity,amendment_id,superseded_by_amendment_id,price_agreement_id,unit_weight,already_billed_quantity,to_char(requested_on,'YYYY-MM-DD'),to_char(confirmed_on,'YYYY-MM-DD')";
const LINE_COUNT: usize = 17;
const CHARGE_COLUMNS: &str =
    "id,line_number,description,charge_type,supplier_id,currency_code,amount,allocation_method";
const EVENT_COLUMNS: &str =
    "id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at";
const AMENDMENT_COLUMNS: &str =
    "id,amendment_number,reason,amended_by_user_id,amended_by_impersonator_id,occurred_at";

mod browse;
mod writes;
pub use browse::DeliveryFilter;
pub(crate) use browse::{browse, for_requests, receivable, LinkedOrder};
pub(crate) use writes::*;

fn status(value: &str) -> Result<OrderStatus> {
    OrderStatus::parse(value).ok_or(Error::Internal)
}

pub(crate) fn from_row(row: &Row) -> Result<Order> {
    let company_id: i64 = row.try_get(1)?;
    if company_id < 1 {
        return Err(Error::NotFound);
    }
    Ok(Order {
        id: row.try_get(0)?,
        company_id,
        order_number: row.try_get(2)?,
        status: status(row.try_get(3)?)?,
        purchase_request_id: row.try_get(4)?,
        purchase_request_number: None,
        supplier_id: row.try_get(5)?,
        supplier: None,
        currency_code: row.try_get(6)?,
        minor_units: money::DEFAULT_MINOR_UNITS,
        reference: row.try_get(7)?,
        notes: row.try_get(8)?,
        expected_on: row.try_get(9)?,
        amendment_count: row.try_get(10)?,
        version: row.try_get(25)?,
        approval_request_id: row.try_get(26)?,
        approval_pending: row.try_get(27)?,
        deliver_to: row.try_get(28)?,
        confirmation_requested: row.try_get(29)?,
        created_by_user_id: row.try_get(11)?,
        created_by_impersonator_id: row.try_get(12)?,
        submitted_by_user_id: row.try_get(13)?,
        submitted_at: row.try_get(14)?,
        approved_by_user_id: row.try_get(15)?,
        approved_at: row.try_get(16)?,
        sent_at: row.try_get(17)?,
        closed_at: row.try_get(18)?,
        cancelled_at: row.try_get(19)?,
        inserted_at: row.try_get(20)?,
        updated_at: row.try_get(21)?,
        custom_fields: crate::custom::object(row.try_get(22)?)?,
        opening: row.try_get(23)?,
        opening_reference: row.try_get(24)?,
        lines: Vec::new(),
        subtotal: Decimal::ZERO,
        tax_total: Decimal::ZERO,
        total: Decimal::ZERO,
        events: Vec::new(),
        amendments: Vec::new(),
        charges: Vec::new(),
    })
}

/// A line read from `offset` on. Its total and tax stay zero until `money`
/// sets them, which needs the order's currency.
pub(crate) fn line_at(row: &Row, offset: usize) -> Result<OrderLine> {
    Ok(OrderLine {
        requested_on: row.try_get(offset + 15)?,
        confirmed_on: row.try_get(offset + 16)?,
        id: row.try_get(offset)?,
        line_number: row.try_get(offset + 1)?,
        description: row.try_get(offset + 2)?,
        external_item_ref: row.try_get(offset + 3)?,
        quantity: row.try_get(offset + 4)?,
        unit: row.try_get(offset + 5)?,
        unit_price: row.try_get(offset + 6)?,
        unit_weight: row.try_get(offset + 13)?,
        tax_code_id: row.try_get(offset + 7)?,
        tax_rate: row.try_get(offset + 8)?,
        received_quantity: row.try_get(offset + 9)?,
        already_billed_quantity: row.try_get(offset + 14)?,
        amendment_id: row.try_get(offset + 10)?,
        superseded_by_amendment_id: row.try_get(offset + 11)?,
        price_agreement_id: row.try_get(offset + 12)?,
        line_total: Decimal::ZERO,
        tax_amount: Decimal::ZERO,
    })
}

fn event_from_row(row: &Row) -> Result<OrderEvent> {
    Ok(OrderEvent {
        id: row.try_get(0)?,
        from_status: row.try_get::<_, Option<&str>>(1)?.map(status).transpose()?,
        to_status: status(row.try_get(2)?)?,
        actor_user_id: row.try_get(3)?,
        actor_impersonator_id: row.try_get(4)?,
        reason: row.try_get(5)?,
        occurred_at: row.try_get(6)?,
    })
}

/// The audit view of an order header: its facts and lifecycle actors, not
/// its bookkeeping stamps.
pub(crate) fn to_json(order: &Order) -> Value {
    json!({
        "id": order.id, "order_number": order.order_number, "status": order.status.as_str(),
        "purchase_request_id": order.purchase_request_id, "supplier_id": order.supplier_id,
        "currency_code": order.currency_code, "reference": order.reference,
        "confirmation_requested":order.confirmation_requested, "deliver_to":order.deliver_to, "notes": order.notes, "expected_on": order.expected_on,
        "amendment_count": order.amendment_count, "version": order.version,
        "approval_request_id": order.approval_request_id, "approval_pending": order.approval_pending,
        "created_by_user_id": order.created_by_user_id,
        "created_by_impersonator_id": order.created_by_impersonator_id,
        "submitted_by_user_id": order.submitted_by_user_id,
        "approved_by_user_id": order.approved_by_user_id,
        "custom_fields": order.custom_fields,
        "opening": order.opening, "opening_reference": order.opening_reference,
    })
}

pub(crate) fn line_json(order_id: i64, line: &OrderLine) -> Value {
    json!({
        "id": line.id, "order_id": order_id, "line_number": line.line_number,
        "description": line.description, "external_item_ref": line.external_item_ref,
        "quantity": line.quantity.to_string(), "unit": line.unit,
        "unit_price": line.unit_price.to_string(),
        "unit_weight": line.unit_weight.map(|w| w.to_string()),
        "tax_code_id": line.tax_code_id,
        "tax_rate": line.tax_rate.map(|rate| rate.to_string()),
        "requested_on": line.requested_on, "confirmed_on": line.confirmed_on,
        "received_quantity": line.received_quantity.to_string(),
        "already_billed_quantity": line.already_billed_quantity.to_string(),
        "amendment_id": line.amendment_id,
        "superseded_by_amendment_id": line.superseded_by_amendment_id,
        "price_agreement_id": line.price_agreement_id,
    })
}

/// [`line_json`] with the line's money, for a reader rather than the audit.
pub(crate) fn priced_line_json(order_id: i64, line: &OrderLine) -> Value {
    let mut value = line_json(order_id, line);
    value["line_total"] = json!(line.line_total.to_string());
    value["tax_amount"] = json!(line.tax_amount.to_string());
    value
}

pub(crate) fn line_change(order_id: i64, old: Option<&OrderLine>, new: &OrderLine) -> Change {
    Change {
        kind: "supply_chain.purchasing.order_line".into(),
        id: new.id,
        old: old.map_or_else(|| json!({}), |line| line_json(order_id, line)),
        new: line_json(order_id, new),
    }
}

/// The current lines (not superseded) of each order in `ids`, by line number.
pub(crate) async fn current_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<OrderLine>>> {
    let rows = client
        .query(
            &format!(
                "SELECT order_id,{LINE_COLUMNS} FROM supply_chain_purchasing_order_lines \
                 WHERE tenant_id=$1 AND order_id = ANY($2) AND superseded_by_amendment_id IS NULL ORDER BY order_id,line_number"
            ),
            &[&tenant, &ids],
        )
        .await?;
    let mut lines: HashMap<i64, Vec<OrderLine>> = HashMap::new();
    for row in &rows {
        lines
            .entry(row.try_get(0)?)
            .or_default()
            .push(line_at(row, 1)?);
    }
    Ok(lines)
}

fn charge_at(row: &Row, offset: usize) -> Result<OrderCharge> {
    let method: &str = row.try_get(offset + 7)?;
    Ok(OrderCharge {
        id: row.try_get(offset)?,
        line_number: row.try_get(offset + 1)?,
        description: row.try_get(offset + 2)?,
        charge_type: row.try_get(offset + 3)?,
        supplier_id: row.try_get(offset + 4)?,
        currency_code: row.try_get(offset + 5)?,
        amount: row.try_get(offset + 6)?,
        minor_units: money::DEFAULT_MINOR_UNITS,
        allocation_method: AllocationMethod::parse(method).ok_or(Error::Internal)?,
    })
}

pub(crate) fn charge_json(order_id: i64, charge: &OrderCharge) -> Value {
    json!({
        "id": charge.id, "order_id": order_id, "line_number": charge.line_number,
        "description": charge.description, "charge_type": charge.charge_type,
        "supplier_id": charge.supplier_id, "currency_code": charge.currency_code,
        "amount": charge.amount.to_string(),
        "allocation_method": charge.allocation_method.as_str(),
    })
}

async fn order_charges(
    client: &(impl GenericClient + Sync),
    ids: &[i64],
) -> Result<HashMap<i64, Vec<OrderCharge>>> {
    let rows = client
        .query(
            &format!(
                "SELECT order_id,{CHARGE_COLUMNS} FROM supply_chain_purchasing_order_charges \
                 WHERE order_id = ANY($1) ORDER BY order_id,line_number"
            ),
            &[&ids],
        )
        .await?;
    let mut map: HashMap<i64, Vec<OrderCharge>> = HashMap::new();
    for row in &rows {
        map.entry(row.try_get(0)?)
            .or_default()
            .push(charge_at(row, 1)?);
    }
    Ok(map)
}

/// Fills each order's current lines, totals, supplier and request number,
/// as Bilimbi's `order_view/5` does for a list or one order.
async fn complete(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    orders: &mut [Order],
) -> Result<()> {
    let ids: Vec<i64> = orders.iter().map(|order| order.id).collect();
    let lines = current_lines(client, scope.tenant(), &ids).await?;
    complete_with_lines(client, scope, company_id, orders, lines).await
}

async fn complete_with_lines(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    orders: &mut [Order],
    mut lines: HashMap<i64, Vec<OrderLine>>,
) -> Result<()> {
    let ids: Vec<i64> = orders.iter().map(|order| order.id).collect();
    let mut charges = order_charges(client, &ids).await?;
    let supplier_ids: Vec<i64> = orders.iter().map(|order| order.supplier_id).collect();
    let suppliers: HashMap<i64, Supplier> =
        suppliers::by_ids(client, scope.tenant(), company_id, &supplier_ids)
            .await?
            .into_iter()
            .map(|supplier| (supplier.id, supplier))
            .collect();
    let request_ids: Vec<i64> = orders
        .iter()
        .filter_map(|order| order.purchase_request_id)
        .collect();
    let numbers: HashMap<i64, i64> = client
        .query(
            "SELECT id,request_number FROM supply_chain_purchasing_requests WHERE tenant_id=$1 AND company_id=$2 AND id = ANY($3)",
            &[&scope.tenant(), &company_id, &request_ids],
        )
        .await?
        .iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect::<Result<_>>()?;
    for order in orders.iter_mut() {
        order.lines = lines.remove(&order.id).unwrap_or_default();
        order.charges = charges.remove(&order.id).unwrap_or_default();
        order.supplier = suppliers.get(&order.supplier_id).cloned();
        order.purchase_request_number = order
            .purchase_request_id
            .and_then(|id| numbers.get(&id).copied());
    }
    money::price_orders(client, scope, orders).await
}

pub(crate) async fn list(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    query: OrderQuery,
) -> Result<Vec<Order>> {
    list_filtered(client, scope, company_id, query, false).await
}

pub(crate) async fn list_non_opening(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    query: OrderQuery,
) -> Result<Vec<Order>> {
    list_filtered(client, scope, company_id, query, true).await
}

async fn list_filtered(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    query: OrderQuery,
    exclude_opening: bool,
) -> Result<Vec<Order>> {
    let status = query.status.map(OrderStatus::as_str);
    let mut orders = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_orders \
                 WHERE tenant_id=$1 AND company_id=$2 AND ($3::text IS NULL OR status=$3) \
                 AND ($4::bigint IS NULL OR supplier_id=$4) \
                 AND (NOT $5::bool OR NOT opening) ORDER BY order_number DESC LIMIT $6"
            ),
            &[
                &scope.tenant(),
                &company_id,
                &status,
                &query.supplier_id,
                &exclude_opening,
                &query.limit,
            ],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    complete(client, scope, company_id, &mut orders).await?;
    Ok(orders)
}

/// Orders in every positive `companies` id, newest `inserted_at` first, then
/// highest id. An empty slice reads nothing. Company 0 is never queried.
pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    query: OrderQuery,
) -> Result<Vec<Order>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let status = query.status.map(OrderStatus::as_str);
    let orders = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_orders \
                 WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0 \
                 AND ($3::text IS NULL OR status=$3) \
                 AND ($4::bigint IS NULL OR supplier_id=$4) ORDER BY inserted_at DESC, id DESC LIMIT $5"
            ),
            &[
                &scope.tenant(),
                &companies,
                &status,
                &query.supplier_id,
                &query.limit,
            ],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    let mut grouped: HashMap<i64, Vec<Order>> = HashMap::new();
    for order in orders {
        grouped.entry(order.company_id).or_default().push(order);
    }
    let mut listed = Vec::new();
    for (company, mut group) in grouped {
        complete(client, scope, company, &mut group).await?;
        listed.extend(group);
    }
    listed.sort_by_key(|order| std::cmp::Reverse((order.inserted_at, order.id)));
    Ok(listed)
}

/// The company that owns `order_id` in this tenant, or `None` when the order
/// is not here. Company 0 is never returned.
pub(crate) async fn company_of(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    order_id: i64,
) -> Result<Option<i64>> {
    Ok(client
        .query_opt(
            "SELECT company_id FROM supply_chain_purchasing_orders WHERE tenant_id=$1 AND id=$2 AND company_id > 0",
            &[&tenant, &order_id],
        )
        .await?
        .map(|row| row.get(0)))
}

/// The header only, `FOR UPDATE` when `lock`: a write reads its order
/// locked, so a transition is judged on the status it will change.
pub(crate) async fn header(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    filter: &str,
    key: i64,
    lock: bool,
) -> Result<Option<Order>> {
    client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_orders WHERE tenant_id=$1 AND company_id=$2 AND {filter}=$3{}",
                if lock { " FOR UPDATE" } else { "" }
            ),
            &[&tenant, &company_id, &key],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// The order's status history and its amendments, oldest first, each
/// amendment with the lines it added and the IDs of those it superseded.
async fn history(client: &(impl GenericClient + Sync), order: &mut Order) -> Result<()> {
    order.events = client
        .query(
            &format!("SELECT {EVENT_COLUMNS} FROM supply_chain_purchasing_order_events WHERE order_id=$1 ORDER BY id"),
            &[&order.id],
        )
        .await?
        .iter()
        .map(event_from_row)
        .collect::<Result<_>>()?;
    let amendments = client
        .query(
            &format!("SELECT {AMENDMENT_COLUMNS} FROM supply_chain_purchasing_order_amendments WHERE order_id=$1 AND amendment_number<=$2 ORDER BY amendment_number"),
            &[&order.id, &order.amendment_count],
        )
        .await?;
    if amendments.is_empty() {
        order.amendments = Vec::new();
        return Ok(());
    }
    let mut lines = client
        .query(
            &format!(
                "SELECT {LINE_COLUMNS} FROM supply_chain_purchasing_order_lines WHERE order_id=$1 \
                 AND tenant_id=(SELECT tenant_id FROM supply_chain_purchasing_orders WHERE id=$1) \
                 AND (amendment_id IS NOT NULL OR superseded_by_amendment_id IS NOT NULL) ORDER BY id"
            ),
            &[&order.id],
        )
        .await?
        .iter()
        .map(|row| line_at(row, 0))
        .collect::<Result<Vec<_>>>()?;
    money::price_lines(&mut lines, order.minor_units);
    order.amendments = amendments
        .iter()
        .map(|row| {
            let id: i64 = row.try_get(0)?;
            Ok(Amendment {
                id,
                amendment_number: row.try_get(1)?,
                reason: row.try_get(2)?,
                amended_by_user_id: row.try_get(3)?,
                amended_by_impersonator_id: row.try_get(4)?,
                occurred_at: row.try_get(5)?,
                lines: lines
                    .iter()
                    .filter(|line| line.amendment_id == Some(id))
                    .cloned()
                    .collect(),
                superseded_line_ids: lines
                    .iter()
                    .filter(|line| line.superseded_by_amendment_id == Some(id))
                    .map(|line| line.id)
                    .collect(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(())
}

/// One order as `get_order` returns it: header, supplier, current lines with
/// totals, history and amendments.
async fn full(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    filter: &str,
    key: i64,
) -> Result<Option<Order>> {
    let Some(order) = header(client, scope.tenant(), company_id, filter, key, false).await? else {
        return Ok(None);
    };
    let mut orders = [order];
    complete(client, scope, company_id, &mut orders).await?;
    let [mut order] = orders;
    history(client, &mut order).await?;
    Ok(Some(order))
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    order_id: i64,
) -> Result<Option<Order>> {
    full(client, scope, company_id, "id", order_id).await
}

pub(crate) async fn supplier_order(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    suppliers: &[i64],
    order_id: i64,
) -> Result<Option<crate::SupplierOrder>> {
    let claims = crate::delivery::NOTICE_CLAIMS;
    let rows = client
        .query(
            &format!(
                "WITH target AS (SELECT {COLUMNS} FROM supply_chain_purchasing_orders \
                   WHERE tenant_id=$1 AND id=$2 AND company_id=ANY($3) AND supplier_id=ANY($4) \
                     AND company_id>0 AND NOT opening AND status IN ('sent','partially_received')),
                 versions AS MATERIALIZED (
                   SELECT o.id AS order_id,v.* FROM target o CROSS JOIN LATERAL
                     supply_chain_purchasing_notice_line_versions($1,o.company_id,o.id) v
                 ), totals AS (
                   SELECT current_line_id,sum(quantity) AS quantity FROM ({claims}) claims GROUP BY current_line_id
                 ), form_lines AS (
                   SELECT current_line_id,min(line_id) AS form_line_id FROM versions GROUP BY current_line_id
                 )
                 SELECT o.*,ol.* FROM target o
                 LEFT JOIN LATERAL (SELECT lines.*,COALESCE(totals.quantity,0) AS announced,form_lines.form_line_id
                   FROM (SELECT {LINE_COLUMNS} \
                   FROM supply_chain_purchasing_order_lines ol \
                   WHERE ol.tenant_id=$1 AND ol.company_id=o.company_id AND ol.order_id=o.id \
                     AND ol.superseded_by_amendment_id IS NULL) lines
                   LEFT JOIN totals ON totals.current_line_id=lines.id
                   LEFT JOIN form_lines ON form_lines.current_line_id=lines.id) ol ON true ORDER BY ol.line_number"
            ),
            &[&scope.tenant(), &order_id, &companies, &suppliers],
        )
        .await?;
    let Some(header) = rows.first() else {
        return Ok(None);
    };
    let order = from_row(header)?;
    let company = order.company_id;
    let mut lines = Vec::new();
    let mut balances = HashMap::new();
    let mut form_lines = HashMap::new();
    const ORDER_COLUMNS: usize = 30;
    for row in &rows {
        if row.try_get::<_, Option<i64>>(ORDER_COLUMNS)?.is_some() {
            let line = line_at(row, ORDER_COLUMNS)?;
            form_lines.insert(line.id, row.try_get("form_line_id")?);
            balances.insert(
                line.id,
                crate::delivery::balance(
                    line.quantity,
                    line.received_quantity,
                    row.try_get("announced")?,
                ),
            );
            lines.push(line);
        }
    }
    let mut orders = [order];
    complete_with_lines(
        client,
        scope,
        company,
        &mut orders,
        HashMap::from([(order_id, lines)]),
    )
    .await?;
    let [mut order] = orders;
    history(client, &mut order).await?;
    Ok(Some(crate::SupplierOrder {
        order,
        balances,
        form_lines,
    }))
}

/// The opening order the company recorded under `reference`, if any.
pub(crate) async fn by_opening_reference(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    reference: &str,
) -> Result<Option<Order>> {
    let row = client
        .query_opt(
            "SELECT id FROM supply_chain_purchasing_orders WHERE tenant_id=$1 AND company_id=$2 AND opening_reference=$3",
            &[&scope.tenant(), &company_id, &reference],
        )
        .await?;
    match row {
        Some(row) => get(client, scope, company_id, row.try_get(0)?).await,
        None => Ok(None),
    }
}

pub(crate) async fn find_by_number(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    order_number: i64,
) -> Result<Option<Order>> {
    full(client, scope, company_id, "order_number", order_number).await
}

/// The order's status and current lines' received quantities in the company.
pub(crate) async fn receipt_state(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    order_id: i64,
) -> Result<Option<OrderReceiptState>> {
    if company_id < 1 {
        return Err(Error::NotFound);
    }
    let Some(row) = client
        .query_opt(
            "SELECT status FROM supply_chain_purchasing_orders WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company_id, &order_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let status = status(row.try_get(0)?)?;
    let lines = client
        .query(
            "SELECT id,received_quantity FROM supply_chain_purchasing_order_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 AND superseded_by_amendment_id IS NULL ORDER BY line_number",
            &[&tenant, &company_id, &order_id],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(OrderLineReceived {
                id: row.try_get(0)?,
                received_quantity: row.try_get(1)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(OrderReceiptState { status, lines }))
}

/// One current or superseded line of an order of the company, with its
/// order's facts.
pub(crate) async fn line_facts(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    line_id: i64,
) -> Result<Option<OrderLineFacts>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT {LINE_COLUMNS},order_id FROM supply_chain_purchasing_order_lines \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3"
            ),
            &[&scope.tenant(), &company_id, &line_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let order_id: i64 = row.try_get(LINE_COUNT)?;
    let Some(mut order) = header(client, scope.tenant(), company_id, "id", order_id, false).await?
    else {
        return Ok(None);
    };
    order.lines = vec![line_at(&row, 0)?];
    let mut priced = [order];
    money::price_orders(client, scope, &mut priced).await?;
    let [mut order] = priced;
    Ok(Some(OrderLineFacts {
        line: order.lines.remove(0),
        order_id: order.id,
        order_number: order.order_number,
        order_status: order.status,
        supplier_id: order.supplier_id,
        currency_code: order.currency_code,
    }))
}

/// The order `FOR UPDATE` with its current lines, charges and money.
async fn current(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    order_id: i64,
) -> Result<Option<Order>> {
    let Some(mut order) = header(client, scope.tenant(), company_id, "id", order_id, true).await?
    else {
        return Ok(None);
    };
    order.lines = current_lines(client, scope.tenant(), &[order.id])
        .await?
        .remove(&order.id)
        .unwrap_or_default();
    order.charges = order_charges(client, &[order.id])
        .await?
        .remove(&order.id)
        .unwrap_or_default();
    let mut priced = [order];
    money::price_orders(client, scope, &mut priced).await?;
    let [order] = priced;
    Ok(Some(order))
}

/// The locked order with its current lines, or the refusal a missing one is.
pub(crate) async fn locked(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
) -> Result<std::result::Result<Order, Refusal>> {
    Ok(current(tx.sql(), scope, company_id, order_id)
        .await?
        .ok_or(Refusal::OrderNotFound))
}

/// Amendment review on the plan's own connection. The caller holds the company
/// lock, so current lines and active tax rates cannot change before execution.
pub(crate) async fn amendment_current(
    client: &dyn bilibi_agent_api::OperationClient,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
) -> Result<Option<Order>> {
    match client.transaction() {
        Some(tx) => current(tx, scope, company_id, order_id).await,
        None => current(client.sql_client().await?, scope, company_id, order_id).await,
    }
}

/// The saved order as `get` reads it inside the write's transaction.
pub(crate) async fn saved(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
) -> Result<Outcome<Order>> {
    get(tx.sql(), scope, company_id, order_id)
        .await?
        .map(Outcome::Saved)
        .ok_or(Error::Internal)
}

pub(crate) fn require_status(
    order: &Order,
    allowed: &[OrderStatus],
    target: &'static str,
) -> std::result::Result<(), Refusal> {
    if allowed.contains(&order.status) {
        Ok(())
    } else {
        Err(Refusal::InvalidTransition {
            status: order.status.as_str(),
            target,
        })
    }
}

/// Who acts, from the sealed scope: the signed-in account and any
/// impersonating operator.
pub(crate) fn actor(scope: &Scope) -> (i64, Option<i64>) {
    (
        scope.user(),
        scope.impersonator().map(|operator| operator.user()),
    )
}
