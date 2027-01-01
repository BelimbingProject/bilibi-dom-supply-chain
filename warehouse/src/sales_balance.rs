//! Current dispatches and active picks share one balance, before pagination.
//! The caller has proved company access and, on writes, locked that company.
use crate::picking_types::{PickCap, PickLimit, ShippedProvenance};
use crate::{ConfirmedSalesOrder, PickingList, Warehouse};
use bilibi_database::{Error, Result};
use bilibi_ports::{on_client, PortClient, PortError};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SHIPPED: &str = "commerce/sales.shipped_lines";

#[derive(Deserialize)]
struct Shipment {
    order_id: i64,
    line_number: i32,
    packing_list_id: Option<i64>,
    quantity: Decimal,
    #[serde(default)]
    delivery_id: Option<i64>,
    #[serde(default)]
    delivery_number: Option<String>,
    #[serde(default)]
    shipped_at: Option<String>,
}

pub(crate) type ProvenanceMap = BTreeMap<(i64, i64, i32), Vec<ShippedProvenance>>;

fn shipment_json(company: i64, row: &Shipment) -> Value {
    json!({
        "company_id": company,
        "order_id": row.order_id,
        "line_number": row.line_number,
        "packing_list_id": row.packing_list_id,
        "quantity": row.quantity.to_string(),
    })
}

impl Warehouse {
    async fn fetch_shipments(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        order: Option<&[i64]>,
    ) -> Result<Vec<(i64, Shipment)>> {
        let mut raw = Vec::new();
        if !self.commerce_mounted && !self.ports.available(SHIPPED) {
            return Ok(raw);
        }
        // Batch only keys. Never load whole orders or issue one call per row.
        let keys = on_client!(client, |c| c
            .query(
                "SELECT l.company_id,l.sales_order_id,l.line_number
             FROM supply_chain_warehouse_sales_order_lines l
             JOIN supply_chain_warehouse_sales_orders o ON o.id=l.warehouse_sales_order_id
             WHERE l.tenant_id=$1 AND l.company_id=ANY($2)
               AND ($3::bigint[] IS NULL OR l.sales_order_id=ANY($3))
               AND o.status='confirmed'
             ORDER BY l.company_id,l.sales_order_id,l.line_number",
                &[&scope.tenant(), &companies, &order]
            )
            .await)?;
        for group in keys.chunk_by(|a, b| a.get::<_, i64>(0) == b.get::<_, i64>(0)) {
            let company: i64 = group[0].try_get(0)?;
            for batch in group.chunks(2000) {
                let lines: Vec<_> = batch
                    .iter()
                    .map(|row| {
                        json!({
                            "order_id":row.get::<_,i64>(1), "line_number":row.get::<_,i32>(2)
                        })
                    })
                    .collect();
                let rows: Vec<Shipment> = self
                    .ports
                    .call(
                        client,
                        scope,
                        SHIPPED,
                        &json!({"company_id":company,"lines":lines}),
                    )
                    .await
                    .map_err(|e| match e {
                        PortError::Refused(error) => error,
                        _ => Error::Internal,
                    })?;
                for row in rows {
                    raw.push((company, row));
                }
            }
        }
        Ok(raw)
    }

    pub(crate) async fn shipments_for(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        order: Option<&[i64]>,
    ) -> Result<Value> {
        let raw = self
            .fetch_shipments(client, scope, companies, order)
            .await?;
        Ok(Value::Array(
            raw.into_iter()
                .map(|(company, row)| shipment_json(company, &row))
                .collect(),
        ))
    }

    pub(crate) async fn shipments_with_provenance(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        order: Option<&[i64]>,
    ) -> Result<(Value, ProvenanceMap)> {
        let raw = self
            .fetch_shipments(client, scope, companies, order)
            .await?;
        let packing_ids: Vec<i64> = raw
            .iter()
            .filter_map(|(_, row)| row.packing_list_id.filter(|id| *id > 0))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let covered = if packing_ids.is_empty() {
            BTreeMap::new()
        } else {
            let rows = on_client!(client, |c| {
                c
                .query(
                    "SELECT k.company_id,p.sales_order_id,l.source_order_line_number,k.id,\
                            coalesce(sum(i.quantity),0) \
                     FROM supply_chain_warehouse_packing_lists k \
                     JOIN supply_chain_warehouse_packing_package_lines i ON i.packing_list_id=k.id \
                     JOIN supply_chain_warehouse_picking_list_lines l ON l.id=i.picking_list_line_id \
                     JOIN supply_chain_warehouse_picking_lists p ON p.id=l.picking_list_id \
                     WHERE k.tenant_id=$1 AND k.company_id=ANY($2) AND k.id=ANY($3) \
                       AND k.status='packed' AND k.picking_list_id=p.id AND p.status<>'cancelled' \
                       AND ($4::bigint[] IS NULL OR p.sales_order_id=ANY($4)) \
                       AND p.sales_order_id IS NOT NULL AND l.source_order_line_number IS NOT NULL \
                     GROUP BY 1,2,3,4",
                    &[&scope.tenant(), &companies, &packing_ids, &order]
                )
                .await
            })?;
            let mut map = BTreeMap::new();
            for row in rows {
                let key: (i64, i64, i32, i64) = (
                    row.try_get(0)?,
                    row.try_get(1)?,
                    row.try_get(2)?,
                    row.try_get(3)?,
                );
                let qty: Decimal = row.try_get(4)?;
                map.insert(key, qty);
            }
            map
        };
        let mut shipped = Vec::with_capacity(raw.len());
        let mut provenance = ProvenanceMap::new();
        for (company, row) in raw {
            shipped.push(shipment_json(company, &row));
            let covered_qty = row
                .packing_list_id
                .and_then(|pid| {
                    covered
                        .get(&(company, row.order_id, row.line_number, pid))
                        .copied()
                })
                .unwrap_or(Decimal::ZERO);
            let extra = row.quantity - covered_qty;
            if extra <= Decimal::ZERO {
                continue;
            }
            let delivery_id = row.delivery_id.filter(|id| *id > 0);
            let delivery_number = row
                .delivery_number
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let shipped_at = row
                .shipped_at
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if delivery_id.is_some() || delivery_number.is_some() || shipped_at.is_some() {
                provenance
                    .entry((company, row.order_id, row.line_number))
                    .or_default()
                    .push(ShippedProvenance {
                        delivery_id,
                        delivery_number,
                        shipped_at,
                        quantity: extra,
                    });
            }
        }
        Ok((Value::Array(shipped), provenance))
    }
}

// $1 tenant, $2 companies, $3 shipments, $4 optional order. Deduct only the
// shipment above the quantity already counted in that exact completed pack.
// A different pick on the same order line must still consume its allocation.
pub(crate) const BALANCES: &str = "
WITH picks AS (
    SELECT p.company_id,p.sales_order_id,l.source_order_line_number AS line_number,
           sum(l.requested_quantity-l.short_quantity) AS allocated
    FROM supply_chain_warehouse_picking_lists p
    JOIN supply_chain_warehouse_picking_list_lines l ON l.picking_list_id=p.id
    WHERE p.tenant_id=$1 AND p.company_id=ANY($2) AND p.status<>'cancelled'
      AND p.sales_order_id IS NOT NULL AND ($4::bigint[] IS NULL OR p.sales_order_id=ANY($4))
    GROUP BY 1,2,3
), dispatched AS (
    SELECT s.company_id,s.order_id,s.line_number,
           sum(greatest(s.quantity-coalesce(covered.qty,0),0)) AS extra
    FROM jsonb_to_recordset($3) AS s(company_id bigint,order_id bigint,line_number integer,
                                   packing_list_id bigint,quantity numeric)
    LEFT JOIN LATERAL (
        SELECT sum(i.quantity) AS qty
        FROM supply_chain_warehouse_packing_lists k
        JOIN supply_chain_warehouse_packing_package_lines i ON i.packing_list_id=k.id
        JOIN supply_chain_warehouse_picking_list_lines l ON l.id=i.picking_list_line_id
        JOIN supply_chain_warehouse_picking_lists p ON p.id=l.picking_list_id
        WHERE k.tenant_id=$1 AND k.company_id=s.company_id AND k.id=s.packing_list_id
          AND k.status='packed' AND k.picking_list_id=p.id AND p.status<>'cancelled'
          AND p.sales_order_id=s.order_id AND l.source_order_line_number=s.line_number
    ) covered ON s.packing_list_id IS NOT NULL
    GROUP BY 1,2,3
), balances AS (
    SELECT l.*,coalesce(p.allocated,0) AS allocated_quantity,
           coalesce(d.extra,0) AS shipped_elsewhere,
           l.ordered_quantity-coalesce(p.allocated,0)-coalesce(d.extra,0) AS balance
    FROM supply_chain_warehouse_sales_order_lines l
    LEFT JOIN picks p ON p.company_id=l.company_id AND p.sales_order_id=l.sales_order_id
      AND p.line_number=l.line_number
    LEFT JOIN dispatched d ON d.company_id=l.company_id AND d.order_id=l.sales_order_id
      AND d.line_number=l.line_number
    WHERE l.tenant_id=$1 AND l.company_id=ANY($2) AND ($4 IS NULL OR l.sales_order_id=ANY($4))
)";

/// Give this list back only its unpicked reservations. Already picked stock
/// stays allocated, even if a packing list has since shipped. Split rows
/// consume their common source balance in pick sequence.
fn limit_pick(list: &mut PickingList, order: &ConfirmedSalesOrder, provenance: &ProvenanceMap) {
    if order.status != "confirmed" {
        let cap = if order.status == "cancelled" {
            PickCap::SalesOrderCancelled
        } else {
            PickCap::SalesOrderNotConfirmed
        };
        for line in &mut list.lines {
            if line.source_order_line_number.is_some() {
                line.pick_limit = Some(PickLimit {
                    pickable: Decimal::ZERO,
                    cap: (line.outstanding() > Decimal::ZERO).then_some(cap),
                    shipments: Vec::new(),
                });
            }
        }
        return;
    }
    let mut available = BTreeMap::new();
    let mut without_shipped = BTreeMap::new();
    for source in &order.lines {
        let bal = source.balance();
        available.insert(source.line_number, bal);
        without_shipped.insert(
            source.line_number,
            bal + source.shipped_elsewhere.max(Decimal::ZERO),
        );
    }
    for line in &list.lines {
        if let Some(number) = line.source_order_line_number {
            let out = line.outstanding();
            if let Some(left) = available.get_mut(&number) {
                *left += out;
            }
            if let Some(left) = without_shipped.get_mut(&number) {
                *left += out;
            }
        }
    }
    for line in &mut list.lines {
        if let Some(number) = line.source_order_line_number {
            let out = line.outstanding();
            let left = available.entry(number).or_default();
            let qty = out.min((*left).max(Decimal::ZERO));
            *left -= qty;

            let unshipped_left = without_shipped.entry(number).or_default();
            let qty_without_shipped = out.min((*unshipped_left).max(Decimal::ZERO));
            *unshipped_left -= qty_without_shipped;

            let cap = if qty < out {
                let shipped = (qty_without_shipped - qty).max(Decimal::ZERO);
                if shipped > Decimal::ZERO {
                    Some(PickCap::AlreadyShipped(shipped))
                } else {
                    Some(PickCap::Unavailable)
                }
            } else {
                None
            };
            let shipments = if matches!(cap, Some(PickCap::AlreadyShipped(_))) {
                provenance
                    .get(&(order.company_id, order.sales_order_id, number))
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            line.pick_limit = Some(PickLimit {
                pickable: qty,
                cap,
                shipments,
            });
        }
    }
}

impl Warehouse {
    pub(crate) async fn limit_picks(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        lists: &mut [PickingList],
    ) -> Result<()> {
        let mut companies = std::collections::BTreeSet::new();
        let mut ids = Vec::new();
        for list in lists.iter().filter(|list| list.status.can_pick()) {
            if let Some(id) = list.sales_order_id {
                ids.push(id);
                companies.insert(list.company_id);
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        let company_list: Vec<i64> = companies.into_iter().collect();
        let (shipments, provenance) = self
            .shipments_with_provenance(client, scope, &company_list, Some(&ids))
            .await?;
        let orders = self
            .sales_orders_with_shipments(
                client,
                scope,
                &company_list,
                Some(&ids),
                &shipments,
                crate::SalesOrderQuery {
                    open_only: false,
                    limit: i64::MAX,
                },
            )
            .await?;
        let orders: BTreeMap<_, _> = orders
            .iter()
            .map(|o| ((o.company_id, o.sales_order_id), o))
            .collect();
        for list in lists.iter_mut().filter(|list| list.status.can_pick()) {
            if let Some(id) = list.sales_order_id {
                let order = orders.get(&(list.company_id, id)).ok_or(Error::NotFound)?;
                limit_pick(list, order, &provenance);
            }
        }
        Ok(())
    }

    pub(crate) async fn pick_lists(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        query: crate::PickingListQuery,
    ) -> Result<Vec<PickingList>> {
        let mut lists = on_client!(client, |c| crate::picking_records::list_in(
            c,
            scope.tenant(),
            companies,
            query
        )
        .await)?;
        self.limit_picks(client, scope, &mut lists).await?;
        Ok(lists)
    }

    pub(crate) async fn pick_sheet(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Option<PickingList>> {
        let mut list = on_client!(client, |c| crate::picking_records::get(
            c,
            scope.tenant(),
            company,
            id,
            true
        )
        .await)?;
        self.limit_picks(client, scope, list.as_mut_slice()).await?;
        Ok(list)
    }
}

pub(crate) fn check_draft(
    list: &PickingList,
    order: &ConfirmedSalesOrder,
) -> std::result::Result<(), crate::Refusal> {
    if order.status != "confirmed" {
        return Err(crate::Refusal::SalesOrderNotOpen);
    }
    for source in &order.lines {
        if source.balance() < Decimal::ZERO
            && list
                .lines
                .iter()
                .any(|l| l.source_order_line_number == Some(source.line_number))
        {
            return Err(crate::Refusal::SalesOrderNotOpen);
        }
    }
    Ok(())
}
