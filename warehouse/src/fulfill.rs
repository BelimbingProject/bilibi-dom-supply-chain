//! Shipment and receipt fulfillment writes for SupplyChain.Warehouse.
use crate::events;
use crate::lifecycle::read_in_transit_location;
use crate::records::{
    self, change, header_json, total_in_transit, total_ordered, total_received, total_shipped,
    HEADER,
};
use crate::validate::{self, Checks, ValidReceiptLine, ValidShipmentLine};
use crate::{
    FieldError, NewReceipt, NewShipment, Outcome, Refusal, TransferOrder, TransferStatus, Warehouse,
};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::BTreeMap;

macro_rules! refuse {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(reason) => return Ok(Outcome::Refused(reason)),
        }
    };
}

pub(crate) async fn ship(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &NewShipment,
) -> Result<Outcome<TransferOrder>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::OrderNotFound));
    if !current.status.can_ship() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "in_transit",
        }));
    }
    let ordered = total_ordered(&current);
    let shipped_before = total_shipped(&current);
    if shipped_before >= ordered {
        return Ok(Outcome::Refused(Refusal::NothingToShip));
    }
    let in_transit_code = match current.in_transit_location_code.clone() {
        Some(code) => code,
        None => match read_in_transit_location(tx.sql(), service, scope, company).await? {
            Some(code) => code,
            None => return Ok(Outcome::Refused(Refusal::InTransitLocationRequired)),
        },
    };
    if in_transit_code == current.source_location_code
        || in_transit_code == current.destination_location_code
    {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "in_transit_location_code",
            "must differ from both source and destination locations",
        )])));
    }

    let mut checks = Checks::default();
    let shipped_on = input
        .shipped_on
        .as_ref()
        .map(|raw| checks.take(validate::date("shipped_on", raw)));
    let carrier_reference = checks.take(validate::text(
        "carrier_reference",
        &input.carrier_reference,
        100,
        false,
    ));
    let notes = checks.take(validate::text("notes", &input.notes, 1000, false));
    refuse!(checks.finish());

    let valid_lines: Vec<ValidShipmentLine> =
        refuse!(validate::shipment_lines(&current, &input.lines));
    let mut added_by_line: BTreeMap<i64, Decimal> = BTreeMap::new();
    for line in &valid_lines {
        *added_by_line
            .entry(line.transfer_order_line_id)
            .or_default() += line.quantity;
    }
    let shipped_now: Decimal = valid_lines.iter().map(|l| l.quantity).sum();
    let shipped_after = shipped_before + shipped_now;
    let received_now = total_received(&current);
    let next_status = if received_now > Decimal::ZERO {
        TransferStatus::PartiallyReceived
    } else if shipped_after >= ordered {
        TransferStatus::InTransit
    } else {
        TransferStatus::PartiallyShipped
    };

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    let in_transit_copy = in_transit_code.clone();
    let shipment_id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let imp = scope_copy.impersonator().map(|i| i.user());
                let tenant = scope_copy.tenant();
                let srow = sql
                    .query_one(
                        "INSERT INTO supply_chain_warehouse_transfer_shipments \
                         (tenant_id,company_id,transfer_order_id,shipped_on,\
                          source_location_code,in_transit_location_code,carrier_reference,\
                          notes,shipped_by_user_id,shipped_by_impersonator_id) \
                         VALUES($1,$2,$3,COALESCE($4::text::date,base_company_today($1,$2)),\
                          $5,$6,$7,$8,$9,$10) \
                         RETURNING id,shipment_number",
                        &[
                            &tenant,
                            &company,
                            &id,
                            &shipped_on,
                            &old_snapshot.source_location_code,
                            &in_transit_copy,
                            &carrier_reference,
                            &notes,
                            &scope_copy.user(),
                            &imp,
                        ],
                    )
                    .await?;
                let shipment_id: i64 = srow.try_get("id")?;
                let shipment_number: i32 = srow.try_get("shipment_number")?;
                let mut changes = vec![change(
                    "transfer_shipment",
                    shipment_id,
                    json!({}),
                    json!({
                        "transfer_order_id": id,
                        "shipment_number": shipment_number,
                        "source_location_code": old_snapshot.source_location_code,
                        "in_transit_location_code": in_transit_copy,
                        "carrier_reference": carrier_reference,
                    }),
                )];
                for line in &valid_lines {
                    let lrow = sql
                        .query_one(
                            "INSERT INTO supply_chain_warehouse_transfer_shipment_lines \
                             (tenant_id,company_id,shipment_id,transfer_order_id,transfer_order_line_id,\
                              line_number,item_ref,unit,lot_code,shipped_quantity) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &shipment_id,
                                &id,
                                &line.transfer_order_line_id,
                                &line.line_number,
                                &line.item_ref,
                                &line.unit,
                                &line.lot_code,
                                &line.quantity,
                            ],
                        )
                        .await?;
                    let sl_id: i64 = lrow.try_get(0)?;
                    changes.push(change(
                        "transfer_shipment_line",
                        sl_id,
                        json!({}),
                        json!({
                            "shipment_id": shipment_id,
                            "transfer_order_line_id": line.transfer_order_line_id,
                            "item_ref": line.item_ref,
                            "unit": line.unit,
                            "lot_code": line.lot_code,
                            "shipped_quantity": line.quantity.to_string(),
                        }),
                    ));
                }
                for (tol_id, delta) in &added_by_line {
                    let old_line = old_snapshot
                        .lines
                        .iter()
                        .find(|l| l.id == *tol_id)
                        .ok_or(Error::Internal)?;
                    sql.execute(
                        "UPDATE supply_chain_warehouse_transfer_order_lines \
                         SET shipped_quantity = shipped_quantity + $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, tol_id, delta],
                    )
                    .await?;
                    let mut new_line = old_line.clone();
                    new_line.shipped_quantity += *delta;
                    changes.push(change(
                        "transfer_order_line",
                        *tol_id,
                        records::order_line_json(id, old_line),
                        records::order_line_json(id, &new_line),
                    ));
                }
                let next_str = next_status.as_str();
                let orow = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_warehouse_transfer_orders AS o SET \
                             status=$4, in_transit_location_code=COALESCE(in_transit_location_code,$5), \
                             first_shipped_at=COALESCE(first_shipped_at, clock_timestamp()), \
                             rule_revision = rule_revision + 1, updated_at=now() \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                        ),
                        &[&tenant, &company, &id, &next_str, &in_transit_copy],
                    )
                    .await?;
                let updated = records::header(&orow)?;
                changes.push(change(
                    "transfer_order",
                    id,
                    header_json(&old_snapshot),
                    header_json(&updated),
                ));
                let note = format!("Shipment #{shipment_number}");
                changes.push(
                    records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        id,
                        Some(old_snapshot.status),
                        next_status,
                        Some(&note),
                    )
                    .await?,
                );
                Ok((shipment_id, changes))
            })
        })
        .await?;

    let saved = records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    let shipment = saved
        .shipments
        .iter()
        .find(|s| s.id == shipment_id)
        .ok_or(Error::Internal)?;
    events::publish_shipment(service, tx, &saved, shipment).await?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn receive(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &NewReceipt,
) -> Result<Outcome<TransferOrder>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::OrderNotFound));
    if !current.status.can_receive() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "received",
        }));
    }
    let in_transit_before = total_in_transit(&current);
    if in_transit_before <= Decimal::ZERO {
        return Ok(Outcome::Refused(Refusal::NothingToReceive));
    }
    let in_transit_code = current
        .in_transit_location_code
        .clone()
        .ok_or(Error::Internal)?;

    let mut checks = Checks::default();
    let received_on = input
        .received_on
        .as_ref()
        .map(|raw| checks.take(validate::date("received_on", raw)));
    let notes = checks.take(validate::text("notes", &input.notes, 1000, false));
    refuse!(checks.finish());

    let valid_lines: Vec<ValidReceiptLine> =
        refuse!(validate::receipt_lines(&current, &input.lines));
    let mut added_by_sline: BTreeMap<i64, Decimal> = BTreeMap::new();
    let mut added_by_oline: BTreeMap<i64, Decimal> = BTreeMap::new();
    for line in &valid_lines {
        *added_by_sline.entry(line.shipment_line_id).or_default() += line.quantity;
        *added_by_oline
            .entry(line.transfer_order_line_id)
            .or_default() += line.quantity;
    }
    let received_now: Decimal = valid_lines.iter().map(|l| l.quantity).sum();
    let received_after = total_received(&current) + received_now;
    let ordered = total_ordered(&current);
    let shipped = total_shipped(&current);
    let next_status = if shipped >= ordered && received_after >= shipped {
        TransferStatus::Received
    } else {
        TransferStatus::PartiallyReceived
    };

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    let receipt_id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let imp = scope_copy.impersonator().map(|i| i.user());
                let tenant = scope_copy.tenant();
                let rrow = sql
                    .query_one(
                        "INSERT INTO supply_chain_warehouse_transfer_receipts \
                         (tenant_id,company_id,transfer_order_id,received_on,\
                          in_transit_location_code,destination_location_code,notes,\
                          received_by_user_id,received_by_impersonator_id) \
                         VALUES($1,$2,$3,COALESCE($4::text::date,base_company_today($1,$2)),\
                          $5,$6,$7,$8,$9) \
                         RETURNING id,receipt_number",
                        &[
                            &tenant,
                            &company,
                            &id,
                            &received_on,
                            &in_transit_code,
                            &old_snapshot.destination_location_code,
                            &notes,
                            &scope_copy.user(),
                            &imp,
                        ],
                    )
                    .await?;
                let receipt_id: i64 = rrow.try_get("id")?;
                let receipt_number: i32 = rrow.try_get("receipt_number")?;
                let mut changes = vec![change(
                    "transfer_receipt",
                    receipt_id,
                    json!({}),
                    json!({
                        "transfer_order_id": id,
                        "receipt_number": receipt_number,
                        "in_transit_location_code": in_transit_code,
                        "destination_location_code": old_snapshot.destination_location_code,
                    }),
                )];
                for line in &valid_lines {
                    let lrow = sql
                        .query_one(
                            "INSERT INTO supply_chain_warehouse_transfer_receipt_lines \
                             (tenant_id,company_id,receipt_id,transfer_order_id,transfer_order_line_id,\
                              shipment_id,shipment_line_id,line_number,item_ref,unit,lot_code,received_quantity) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &receipt_id,
                                &id,
                                &line.transfer_order_line_id,
                                &line.shipment_id,
                                &line.shipment_line_id,
                                &line.line_number,
                                &line.item_ref,
                                &line.unit,
                                &line.lot_code,
                                &line.quantity,
                            ],
                        )
                        .await?;
                    let rl_id: i64 = lrow.try_get(0)?;
                    changes.push(change(
                        "transfer_receipt_line",
                        rl_id,
                        json!({}),
                        json!({
                            "receipt_id": receipt_id,
                            "shipment_line_id": line.shipment_line_id,
                            "item_ref": line.item_ref,
                            "lot_code": line.lot_code,
                            "received_quantity": line.quantity.to_string(),
                        }),
                    ));
                }
                for (sl_id, delta) in &added_by_sline {
                    sql.execute(
                        "UPDATE supply_chain_warehouse_transfer_shipment_lines \
                         SET received_quantity = received_quantity + $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, sl_id, delta],
                    )
                    .await?;
                }
                for (tol_id, delta) in &added_by_oline {
                    let old_line = old_snapshot
                        .lines
                        .iter()
                        .find(|l| l.id == *tol_id)
                        .ok_or(Error::Internal)?;
                    sql.execute(
                        "UPDATE supply_chain_warehouse_transfer_order_lines \
                         SET received_quantity = received_quantity + $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, tol_id, delta],
                    )
                    .await?;
                    let mut new_line = old_line.clone();
                    new_line.received_quantity += *delta;
                    changes.push(change(
                        "transfer_order_line",
                        *tol_id,
                        records::order_line_json(id, old_line),
                        records::order_line_json(id, &new_line),
                    ));
                }
                let next_str = next_status.as_str();
                let orow = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_warehouse_transfer_orders AS o SET \
                             status=$4, received_at=COALESCE(received_at, clock_timestamp()), \
                             rule_revision = rule_revision + 1, updated_at=now() \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                        ),
                        &[&tenant, &company, &id, &next_str],
                    )
                    .await?;
                let updated = records::header(&orow)?;
                changes.push(change(
                    "transfer_order",
                    id,
                    header_json(&old_snapshot),
                    header_json(&updated),
                ));
                let note = format!("Receipt #{receipt_number}");
                changes.push(
                    records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        id,
                        Some(old_snapshot.status),
                        next_status,
                        Some(&note),
                    )
                    .await?,
                );
                Ok((receipt_id, changes))
            })
        })
        .await?;

    let saved = records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    let receipt = saved
        .receipts
        .iter()
        .find(|r| r.id == receipt_id)
        .ok_or(Error::Internal)?;
    events::publish_receipt(service, tx, &saved, receipt).await?;
    Ok(Outcome::Saved(saved))
}
