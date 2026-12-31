//! Running-stack Warehouse slice 1 walkthrough: two-step transfer orders,
//! partial shipments with per-lot allocations, partial receipts, short-close
//! transit variance, v1 domain events, SQL retention triggers and AI Connect parity.
use super::COMPANY;
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_warehouse::{
    InTransitQuery, NewReceipt, NewReceiptLine, NewShipment, NewShipmentLine, NewTransferOrder,
    NewTransferOrderLine, Outcome, Refusal, TransferOrder, TransferOrderChanges,
    TransferOrderQuery, TransferStatus, Warehouse, ORDER_CLOSED, RECEIPT_RECEIVED, SERVICE,
    SHIPMENT_SHIPPED,
};
use bilibi_tenancy::{ProofFuture, Scope};
use rust_decimal::Decimal;
use serde_json::json;
use std::sync::Arc;

pub(crate) mod pdf_engine;
use tokio_postgres::Transaction;

fn check(holds: bool, label: &str) -> Result<()> {
    if !holds {
        eprintln!("WAREHOUSE WALKTHROUGH FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("WH OK: {label}");
    Ok(())
}

fn kept<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        Outcome::Refused(reason) => {
            eprintln!("unexpected warehouse refusal: {}", reason.text());
            Err(Error::Invalid)
        }
        Outcome::CompanyArchived => Err(Error::Invalid),
    }
}

fn refused<T>(outcome: Outcome<T>, label: &str) -> Result<()> {
    if let Outcome::Refused(reason) = outcome {
        println!("WH refused ({label}): {}", reason.text());
        Ok(())
    } else {
        check(false, label)
    }
}

fn order_line(item_ref: &str, description: &str, unit: &str, qty: &str) -> NewTransferOrderLine {
    NewTransferOrderLine {
        item_ref: item_ref.into(),
        description: description.into(),
        unit: unit.into(),
        ordered_quantity: qty.into(),
    }
}

struct Browser<'a> {
    sessions: &'a Sessions,
    token: &'a str,
}

impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.sessions.hold(tx, self.token).await?,
                credential_binding: format!("browser:{}", self.token),
            })
        })
    }
}

async fn sql_refused(db: &Db, label: &str, sql: &str, id: i64) -> Result<()> {
    let client = db.get().await?;
    let res = client.execute(sql, &[&id]).await;
    check(res.is_err(), &format!("SQL refused: {label}"))
}

pub(crate) async fn run(
    services: &Services,
    db: &mut Db,
    manager: &Scope,
    admin: &Scope,
    viewer: &Scope,
) -> Result<()> {
    let warehouse: Arc<Warehouse> = services.get::<Warehouse>(SERVICE)?;
    pdf_engine::configure(db).await?;

    // 1. Viewer cannot read or write.
    check(
        matches!(
            warehouse
                .list_transfer_orders(db, viewer, COMPANY, TransferOrderQuery::default())
                .await,
            Err(Error::Forbidden)
        ),
        "viewer forbidden from listing transfer orders",
    )?;

    // 2. Refusal when shipping without any configured or order in-transit location.
    refused(
        warehouse
            .create_transfer_order(
                db,
                manager,
                COMPANY,
                &NewTransferOrder {
                    source_location_code: "MAIN".into(),
                    destination_location_code: "MAIN".into(),
                    lines: vec![order_line("BOLT-M8", "M8 Bolt", "pcs", "10")],
                    ..NewTransferOrder::default()
                },
            )
            .await?,
        "same source and destination refused",
    )?;

    let invalid = warehouse
        .create_transfer_order(
            db,
            manager,
            COMPANY,
            &NewTransferOrder {
                source_location_code: "MAIN".into(),
                destination_location_code: "SITE-B".into(),
                lines: vec![
                    order_line("BOLT-M8", "M8 Bolt", "pcs", "10"),
                    order_line("", "M6 Bolt", "pcs", "0"),
                ],
                ..NewTransferOrder::default()
            },
        )
        .await?;
    check(
        matches!(invalid, Outcome::Refused(reason) if reason.text() ==
        "Line 2: Item reference is required. Line 2: Quantity must be greater than 0."),
        "a transfer names both fields on the second line",
    )?;

    let no_transit_draft = kept(
        warehouse
            .create_transfer_order(
                db,
                manager,
                COMPANY,
                &NewTransferOrder {
                    source_location_code: "MAIN".into(),
                    destination_location_code: "SITE-B".into(),
                    lines: vec![order_line("BOLT-M8", "M8 Bolt", "pcs", "10")],
                    ..NewTransferOrder::default()
                },
            )
            .await?,
    )?;
    check(
        matches!(
            warehouse
                .ship_transfer_order(
                    db,
                    manager,
                    COMPANY,
                    no_transit_draft.id,
                    &NewShipment {
                        lines: vec![NewShipmentLine {
                            transfer_order_line_id: no_transit_draft.lines[0].id,
                            lot_code: String::new(),
                            quantity: "10".into(),
                        }],
                        ..NewShipment::default()
                    },
                )
                .await?,
            Outcome::Refused(Refusal::InTransitLocationRequired)
        ),
        "shipping refused until in-transit location is set",
    )?;

    // Update draft (including setting, changing, and clearing in_transit_location_code) and cancel it cleanly.
    let updated_draft = kept(
        warehouse
            .update_transfer_order(
                db,
                manager,
                COMPANY,
                no_transit_draft.id,
                &TransferOrderChanges {
                    in_transit_location_code: Some("ROAD-1".into()),
                    reference: Some("CANCEL-TEST".into()),
                    ..TransferOrderChanges::default()
                },
            )
            .await?,
    )?;
    check(
        updated_draft.reference.as_deref() == Some("CANCEL-TEST")
            && updated_draft.in_transit_location_code.as_deref() == Some("ROAD-1"),
        "draft updated reference and in-transit override",
    )?;
    let updated_override = kept(
        warehouse
            .update_transfer_order(
                db,
                manager,
                COMPANY,
                no_transit_draft.id,
                &TransferOrderChanges {
                    in_transit_location_code: Some("ROAD-2".into()),
                    ..TransferOrderChanges::default()
                },
            )
            .await?,
    )?;
    check(
        updated_override.in_transit_location_code.as_deref() == Some("ROAD-2"),
        "draft changed non-null in-transit override",
    )?;
    let cleared_override = kept(
        warehouse
            .update_transfer_order(
                db,
                manager,
                COMPANY,
                no_transit_draft.id,
                &TransferOrderChanges {
                    in_transit_location_code: Some(String::new()),
                    ..TransferOrderChanges::default()
                },
            )
            .await?,
    )?;
    check(
        cleared_override.in_transit_location_code.is_none(),
        "draft cleared non-null in-transit override",
    )?;
    let cancelled = kept(
        warehouse
            .cancel_transfer_order(
                db,
                manager,
                COMPANY,
                cleared_override.id,
                "No longer needed",
            )
            .await?,
    )?;
    check(
        cancelled.status == TransferStatus::Cancelled,
        "draft cancelled",
    )?;

    // 3. Configure company default in-transit location.
    let configured = kept(
        warehouse
            .configure_in_transit_location(db, admin, COMPANY, Some("in-transit"))
            .await?,
    )?;
    check(
        configured.as_deref() == Some("IN-TRANSIT"),
        "configured default in-transit location upper-cased",
    )?;
    check(
        warehouse
            .get_in_transit_location(db, manager, COMPANY)
            .await?
            .as_deref()
            == Some("IN-TRANSIT"),
        "read default in-transit location",
    )?;

    // 4. Multi-line transfer order with partial shipments, lot splits, partial receipt, and short close.
    let multi = kept(
        warehouse
            .create_transfer_order(
                db,
                manager,
                COMPANY,
                &NewTransferOrder {
                    source_location_code: "MAIN".into(),
                    destination_location_code: "SITE-B".into(),
                    reference: "TRUCK-01".into(),
                    notes: "Two-step inter-site transfer".into(),
                    lines: vec![
                        order_line("RESIN-A", "Epoxy Resin A", "kg", "100"),
                        order_line("HARD-B", "Hardener B", "kg", "50"),
                    ],
                    ..NewTransferOrder::default()
                },
            )
            .await?,
    )?;
    let resin_line = multi.lines[0].id;
    let hard_line = multi.lines[1].id;

    // Partial shipment 1: 60 kg RESIN-A split across LOT-R1 (40) + LOT-R2 (20), plus 30 kg HARD-B LOT-H1.
    let after_s1 = kept(
        warehouse
            .ship_transfer_order(
                db,
                manager,
                COMPANY,
                multi.id,
                &NewShipment {
                    shipped_on: Some("2026-12-01".into()),
                    carrier_reference: "WAYBILL-101".into(),
                    lines: vec![
                        NewShipmentLine {
                            transfer_order_line_id: resin_line,
                            lot_code: "LOT-R1".into(),
                            quantity: "40".into(),
                        },
                        NewShipmentLine {
                            transfer_order_line_id: resin_line,
                            lot_code: "LOT-R2".into(),
                            quantity: "20".into(),
                        },
                        NewShipmentLine {
                            transfer_order_line_id: hard_line,
                            lot_code: "LOT-H1".into(),
                            quantity: "30".into(),
                        },
                    ],
                    ..NewShipment::default()
                },
            )
            .await?,
    )?;
    check(
        after_s1.status == TransferStatus::PartiallyShipped
            && after_s1.in_transit_location_code.as_deref() == Some("IN-TRANSIT"),
        "partial shipment 1 moved order to partially_shipped and locked in-transit location",
    )?;

    // Partial shipment 2: remaining 40 kg RESIN-A LOT-R3, plus 20 kg HARD-B LOT-H2.
    let after_s2 = kept(
        warehouse
            .ship_transfer_order(
                db,
                admin,
                COMPANY,
                multi.id,
                &NewShipment {
                    shipped_on: Some("2026-12-02".into()),
                    carrier_reference: "WAYBILL-102".into(),
                    lines: vec![
                        NewShipmentLine {
                            transfer_order_line_id: resin_line,
                            lot_code: "LOT-R3".into(),
                            quantity: "40".into(),
                        },
                        NewShipmentLine {
                            transfer_order_line_id: hard_line,
                            lot_code: "LOT-H2".into(),
                            quantity: "20".into(),
                        },
                    ],
                    ..NewShipment::default()
                },
            )
            .await?,
    )?;
    check(
        after_s2.status == TransferStatus::InTransit && after_s2.shipments.len() == 2,
        "partial shipment 2 moved order to in_transit with 2 shipments",
    )?;

    // Verify in-transit list shows all 5 shipped lot lines.
    let transit_rows = warehouse
        .list_in_transit(db, manager, COMPANY, InTransitQuery::default())
        .await?;
    check(
        transit_rows.len() == 5,
        "list_in_transit shows all 5 shipped lot allocations",
    )?;

    // Partial receipt: receive LOT-R1 (40), partial LOT-R2 (15 of 20), and LOT-H1 (30).
    let sl_r1 = after_s2.shipments[0].lines[0].id;
    let sl_r2 = after_s2.shipments[0].lines[1].id;
    let sl_h1 = after_s2.shipments[0].lines[2].id;

    refused(
        warehouse
            .receive_transfer_order(
                db,
                manager,
                COMPANY,
                multi.id,
                &NewReceipt {
                    lines: vec![NewReceiptLine {
                        shipment_line_id: sl_r2,
                        quantity: "25".into(),
                    }],
                    ..NewReceipt::default()
                },
            )
            .await?,
        "over-receive beyond shipped lot quantity refused",
    )?;

    let after_r1 = kept(
        warehouse
            .receive_transfer_order(
                db,
                manager,
                COMPANY,
                multi.id,
                &NewReceipt {
                    received_on: Some("2026-12-03".into()),
                    notes: "Partial arrival at Site B".into(),
                    lines: vec![
                        NewReceiptLine {
                            shipment_line_id: sl_r1,
                            quantity: "40".into(),
                        },
                        NewReceiptLine {
                            shipment_line_id: sl_r2,
                            quantity: "15".into(),
                        },
                        NewReceiptLine {
                            shipment_line_id: sl_h1,
                            quantity: "30".into(),
                        },
                    ],
                },
            )
            .await?,
    )?;
    check(
        after_r1.status == TransferStatus::PartiallyReceived,
        "partial receipt moved order to partially_received",
    )?;
    refused(
        warehouse
            .cancel_transfer_order(db, manager, COMPANY, multi.id, "Cannot cancel after ship")
            .await?,
        "cancel after ship refused",
    )?;

    // Verify remaining in-transit lots: LOT-R2 (5), LOT-R3 (40), LOT-H2 (20).
    let rem_transit = warehouse
        .list_in_transit(db, manager, COMPANY, InTransitQuery::default())
        .await?;
    check(
        rem_transit.len() == 3
            && rem_transit
                .iter()
                .map(|r| r.in_transit_quantity)
                .sum::<Decimal>()
                == Decimal::from(65),
        "remaining in-transit balances equal 65 across 3 lots",
    )?;

    // Short close: posts 65 in-transit remainder as transit variance, zero left in transit.
    let closed_multi = kept(
        warehouse
            .close_transfer_order(
                db,
                manager,
                COMPANY,
                multi.id,
                "Remainder damaged in transit",
            )
            .await?,
    )?;
    check(
        closed_multi.status == TransferStatus::Closed,
        "short-close transitioned order to closed",
    )?;
    let variance_sum: Decimal = closed_multi
        .lines
        .iter()
        .map(|l| l.transit_variance_quantity)
        .sum();
    check(
        variance_sum == Decimal::from(65),
        "short-close recorded exact 65 transit variance",
    )?;
    let after_close_transit = warehouse
        .list_in_transit(db, manager, COMPANY, InTransitQuery::default())
        .await?;
    check(
        after_close_transit.is_empty(),
        "zero stock remains in transit after close",
    )?;

    // 5. SQL triggers protect closed transfer orders, lines, shipments, receipts and events.
    sql_refused(
        db,
        "update closed transfer order",
        "UPDATE supply_chain_warehouse_transfer_orders SET notes='tamper' WHERE id=$1",
        multi.id,
    )
    .await?;
    sql_refused(
        db,
        "insert line into closed transfer order",
        "INSERT INTO supply_chain_warehouse_transfer_order_lines \
         (tenant_id, company_id, transfer_order_id, line_number, item_ref, unit, ordered_quantity) \
         VALUES (1, 1, $1, 99, 'TAMPER', 'pcs', 1)",
        multi.id,
    )
    .await?;
    sql_refused(
        db,
        "delete closed order lines",
        "DELETE FROM supply_chain_warehouse_transfer_order_lines WHERE transfer_order_id=$1",
        multi.id,
    )
    .await?;
    sql_refused(
        db,
        "delete transfer events",
        "DELETE FROM supply_chain_warehouse_transfer_events WHERE transfer_order_id=$1",
        multi.id,
    )
    .await?;

    // 6. Verify version 1 outbox events recorded in base_events.
    {
        let client = db.get().await?;
        let subject = format!("transfer_order:{}", multi.id);
        let counts = client
            .query_one(
                "SELECT \
                 count(*) FILTER (WHERE name = $2 AND version = 1), \
                 count(*) FILTER (WHERE name = $3 AND version = 1), \
                 count(*) FILTER (WHERE name = $4 AND version = 1) \
                 FROM base_events WHERE tenant_id = 1 AND subject = $1",
                &[
                    &subject,
                    &SHIPMENT_SHIPPED,
                    &RECEIPT_RECEIVED,
                    &ORDER_CLOSED,
                ],
            )
            .await?;
        let shipped_ev: i64 = counts.get(0);
        let received_ev: i64 = counts.get(1);
        let closed_ev: i64 = counts.get(2);
        check(
            shipped_ev == 5 && received_ev == 3 && closed_ev == 3,
            "base_events recorded 5 shipped, 3 received and 3 close variance v1 events",
        )?;
    }

    // 7. Full receipt completion + AI Connect reviewed operations parity + stale revision conflict.
    let accounts = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let login = accounts
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let browser = Browser {
        sessions: &sessions,
        token: &login.token,
    };

    let create_ops = [PlannedOperation {
        key: "supply_chain.warehouse.transfer_order.create".into(),
        input: json!({
            "company_id": COMPANY,
            "source_location_code": "MAIN",
            "destination_location_code": "PLANT-2",
            "in_transit_location_code": "ROAD-TRUCK",
            "reference": "PLAN-TO",
            "lines": [{"item_ref": "STEEL-COIL", "description": "Steel coil", "unit": "kg", "ordered_quantity": "200"}]
        }),
    }];
    let preview = plans
        .preview(db, &browser, &create_ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(preview["valid"] == true, "plan create preview valid")?;
    let committed = plans
        .commit(db, manager, &browser, &create_ops)
        .await
        .map_err(|_| Error::Internal)?;
    let plan_order_id = committed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .ok_or(Error::Internal)?;
    let rev1 = committed["results"][0]["result"]["result"]["record"]["revision"]
        .as_i64()
        .ok_or(Error::Internal)?;
    let plan_line_id = committed["results"][0]["result"]["result"]["record"]["lines"][0]["id"]
        .as_i64()
        .ok_or(Error::Internal)?;

    // Ship full via plan.
    let ship_ops = [PlannedOperation {
        key: "supply_chain.warehouse.transfer_order.ship".into(),
        input: json!({
            "company_id": COMPANY,
            "transfer_order_id": plan_order_id,
            "expected_revision": rev1,
            "lines": [{"transfer_order_line_id": plan_line_id, "lot_code": "COIL-99", "quantity": "200"}]
        }),
    }];
    let ship_preview = plans
        .preview(db, &browser, &ship_ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(ship_preview["valid"] == true, "plan ship preview valid")?;
    let ship_commit = plans
        .commit(db, manager, &browser, &ship_ops)
        .await
        .map_err(|_| Error::Internal)?;
    let rev2 = ship_commit["results"][0]["result"]["result"]["record"]["revision"]
        .as_i64()
        .ok_or(Error::Internal)?;
    let sl_id = ship_commit["results"][0]["result"]["result"]["record"]["shipments"][0]["lines"][0]
        ["id"]
        .as_i64()
        .ok_or(Error::Internal)?;

    // Stale expected_revision must refuse during preview and commit.
    let stale_ops = [PlannedOperation {
        key: "supply_chain.warehouse.transfer_order.receive".into(),
        input: json!({
            "company_id": COMPANY,
            "transfer_order_id": plan_order_id,
            "expected_revision": rev1,
            "lines": [{"shipment_line_id": sl_id, "quantity": "200"}]
        }),
    }];
    let stale_preview = plans
        .preview(db, &browser, &stale_ops)
        .await
        .map_err(|_| Error::Internal)?;
    let stale_commit = plans.commit(db, manager, &browser, &stale_ops).await;
    check(
        stale_preview["valid"] == false && stale_commit.is_err(),
        "stale expected_revision refused on preview and commit",
    )?;

    // Receive full via plan -> status becomes received.
    let recv_ops = [PlannedOperation {
        key: "supply_chain.warehouse.transfer_order.receive".into(),
        input: json!({
            "company_id": COMPANY,
            "transfer_order_id": plan_order_id,
            "expected_revision": rev2,
            "lines": [{"shipment_line_id": sl_id, "quantity": "200"}]
        }),
    }];
    let recv_preview = plans
        .preview(db, &browser, &recv_ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(recv_preview["valid"] == true, "plan receive preview valid")?;
    let recv_commit = plans
        .commit(db, manager, &browser, &recv_ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        recv_commit["results"][0]["result"]["result"]["record"]["status"] == "received",
        "plan receive completed transfer order to received",
    )?;

    // 8. Leave an open in-transit order and a draft order for interactive browser walkthrough.
    let live_order: TransferOrder = kept(
        warehouse
            .create_transfer_order(
                db,
                manager,
                COMPANY,
                &NewTransferOrder {
                    source_location_code: "MAIN".into(),
                    destination_location_code: "SITE-C".into(),
                    expected_ship_on: Some("2026-12-10".into()),
                    expected_receive_on: Some("2026-12-12".into()),
                    reference: "ROAD-402".into(),
                    notes: "Open shipment awaiting arrival".into(),
                    lines: vec![order_line("VALVE-40", "Control Valve 40mm", "pcs", "25")],
                    ..NewTransferOrder::default()
                },
            )
            .await?,
    )?;
    kept(
        warehouse
            .ship_transfer_order(
                db,
                manager,
                COMPANY,
                live_order.id,
                &NewShipment {
                    carrier_reference: "TRUCK-402".into(),
                    lines: vec![NewShipmentLine {
                        transfer_order_line_id: live_order.lines[0].id,
                        lot_code: "LOT-V40-1".into(),
                        quantity: "15".into(),
                    }],
                    ..NewShipment::default()
                },
            )
            .await?,
    )?;
    kept(
        warehouse
            .create_transfer_order(
                db,
                manager,
                COMPANY,
                &NewTransferOrder {
                    source_location_code: "SITE-B".into(),
                    destination_location_code: "MAIN".into(),
                    reference: "RETURN-DRAFT".into(),
                    lines: vec![order_line("PALLET-EU", "Euro Pallet", "pcs", "12")],
                    ..NewTransferOrder::default()
                },
            )
            .await?,
    )?;

    crate::warehouse_picking::exercise_picking_and_packing(
        services,
        db,
        &warehouse,
        &plans,
        admin,
        manager,
        viewer,
        &login.token,
        &browser,
    )
    .await?;

    let _ = accounts.logout(db, &login.token, &login.csrf).await;
    Ok(())
}
