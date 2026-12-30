//! Current dispatches and active picks share one balance, before pagination.
//! The caller has proved company access and, on writes, locked that company.
use crate::picking_types::{PickCap, PickLimit};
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
}

impl Warehouse {
    pub(crate) async fn shipments_for(
        &self,
        client: PortClient<'_>,
        scope: &Scope,
        companies: &[i64],
        order: Option<&[i64]>,
    ) -> Result<Value> {
        let mut shipped = Vec::new();
        if !self.commerce_mounted && !self.ports.available(SHIPPED) {
            return Ok(Value::Array(shipped));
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
                    shipped.push(json!({"company_id":company,"order_id":row.order_id,
                        "line_number":row.line_number,"packing_list_id":row.packing_list_id,
                        "quantity":row.quantity.to_string()}));
                }
            }
        }
        Ok(Value::Array(shipped))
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
pub(crate) fn limit_pick(list: &mut PickingList, order: &ConfirmedSalesOrder) {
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
            line.pick_limit = Some(PickLimit { pickable: qty, cap });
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
        let orders = self
            .sales_orders(
                client,
                scope,
                &companies.into_iter().collect::<Vec<_>>(),
                Some(&ids),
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
                limit_pick(list, order);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfirmedSalesOrderLine, PickingListLine, PickingStatus};
    use std::time::SystemTime;

    fn order(status: &str, ordered: i64, allocated: i64, shipped: i64) -> ConfirmedSalesOrder {
        ConfirmedSalesOrder {
            id: 1,
            company_id: 1,
            sales_order_id: 20,
            sales_order_number: "SO-20".into(),
            sales_order_revision: 1,
            status: status.into(),
            customer_kind: None,
            customer_id: None,
            customer_code: None,
            part_count: 1,
            parts_received: 1,
            confirmed_at: SystemTime::UNIX_EPOCH,
            cancelled_at: None,
            lines: vec![ConfirmedSalesOrderLine {
                id: 1,
                line_number: 1,
                product_id: None,
                item_ref: "BRACKET".into(),
                description: Some("Brackets".into()),
                unit: "pcs".into(),
                ordered_quantity: Decimal::from(ordered),
                allocated_quantity: Decimal::from(allocated),
                shipped_elsewhere: Decimal::from(shipped),
            }],
        }
    }

    fn line(id: i64, line_number: i32, requested: i64, picked: i64) -> PickingListLine {
        PickingListLine {
            id,
            line_number,
            source_order_line_number: Some(1),
            product_id: None,
            item_ref: "BRACKET".into(),
            description: Some("Brackets".into()),
            unit: "pcs".into(),
            bin_code: None,
            pick_sequence: line_number,
            requested_quantity: Decimal::from(requested),
            picked_quantity: Decimal::from(picked),
            short_quantity: Decimal::ZERO,
            short_reason: None,
            pick_limit: None,
        }
    }

    fn list(lines: Vec<PickingListLine>) -> PickingList {
        PickingList {
            id: 10,
            company_id: 1,
            picking_number: 1,
            status: PickingStatus::InProgress,
            warehouse_location_code: "EAST".into(),
            sales_order_id: Some(20),
            sales_order_number: Some("SO-20".into()),
            customer_kind: None,
            customer_id: None,
            customer_code: None,
            reference: None,
            notes: None,
            cancel_reason: None,
            created_by_user_id: 1,
            created_by_impersonator_id: None,
            picked_at: None,
            packed_at: None,
            cancelled_by_user_id: None,
            cancelled_by_impersonator_id: None,
            cancelled_at: None,
            revision: 1,
            created_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            lines,
            allocations: Vec::new(),
            events: Vec::new(),
        }
    }

    #[test]
    fn limit_pick_records_true_cap_reason() {
        let mut cancelled = list(vec![line(1, 1, 10, 0)]);
        limit_pick(&mut cancelled, &order("cancelled", 10, 10, 0));
        assert_eq!(cancelled.lines[0].remaining_quantity(), Decimal::ZERO);
        assert_eq!(
            cancelled.lines[0].pick_cap(),
            Some(PickCap::SalesOrderCancelled)
        );

        let mut unconfirmed = list(vec![line(1, 1, 10, 0)]);
        limit_pick(&mut unconfirmed, &order("closed", 10, 10, 0));
        assert_eq!(unconfirmed.lines[0].remaining_quantity(), Decimal::ZERO);
        assert_eq!(
            unconfirmed.lines[0].pick_cap(),
            Some(PickCap::SalesOrderNotConfirmed)
        );

        let mut split = list(vec![line(1, 1, 6, 0), line(2, 2, 4, 0)]);
        limit_pick(&mut split, &order("confirmed", 10, 10, 5));
        assert_eq!(split.lines[0].remaining_quantity(), Decimal::from(5));
        assert_eq!(
            split.lines[0].pick_cap(),
            Some(PickCap::AlreadyShipped(Decimal::from(1)))
        );
        assert_eq!(split.lines[1].remaining_quantity(), Decimal::ZERO);
        assert_eq!(
            split.lines[1].pick_cap(),
            Some(PickCap::AlreadyShipped(Decimal::from(4)))
        );

        let mut unshipped_over = list(vec![line(1, 1, 10, 0)]);
        limit_pick(&mut unshipped_over, &order("confirmed", 10, 12, 0));
        assert_eq!(
            unshipped_over.lines[0].remaining_quantity(),
            Decimal::from(8)
        );
        assert_eq!(
            unshipped_over.lines[0].pick_cap(),
            Some(PickCap::Unavailable)
        );
    }
}
