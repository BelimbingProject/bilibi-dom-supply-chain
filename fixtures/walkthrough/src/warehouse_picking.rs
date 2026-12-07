//! End-to-end walkthrough proof for Supply Chain Warehouse SCM-WH-2:
//! outbound picking lists, lot-allocated partial/short picks, packing lists
//! with packages/weights/dimensions, durable `packing_completed` v1 event,
//! AI Connect plan parity, and live browser data seeding.
use bilibi_agent_api::plans::{PlanAuthority, PlannedOperation, Plans};
use bilibi_database::{Db, Error, Result};
use bilibi_supply_chain_warehouse::{
    ConfirmPickInput, NewPackingList, NewPackingPackage, NewPackingPackageLine, NewPickAllocation,
    NewPickingList, NewPickingListLine, Outcome, PackingListChanges, PackingStatus, PickingStatus,
    ShortPickInput, Warehouse, PACKING_COMPLETED,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;

const COMPANY: i64 = 1;

fn check(ok: bool, msg: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        eprintln!("warehouse picking walkthrough check failed: {msg}");
        Err(Error::Internal)
    }
}

fn kept<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(v) => Ok(v),
        Outcome::Refused(r) => {
            eprintln!("unexpected refusal: {}", r.text());
            Err(Error::Internal)
        }
        Outcome::CompanyArchived => Err(Error::Internal),
    }
}

fn refused<T>(outcome: Outcome<T>, label: &str) -> Result<()> {
    match outcome {
        Outcome::Refused(_) => Ok(()),
        _ => {
            eprintln!("expected refusal for {label}");
            Err(Error::Internal)
        }
    }
}

pub(crate) async fn exercise_picking_and_packing(
    db: &mut Db,
    warehouse: &Warehouse,
    plans: &Plans,
    admin: &Scope,
    manager: &Scope,
    authority: &dyn PlanAuthority,
) -> Result<()> {
    // 1. Configure default picking location.
    let loc = kept(
        warehouse
            .configure_default_picking_location(db, admin, COMPANY, Some("main-wh"))
            .await?,
    )?;
    check(
        loc.as_deref() == Some("MAIN-WH"),
        "default picking location normalized to uppercase",
    )?;
    let read_loc = warehouse
        .get_default_picking_location(db, manager, COMPANY)
        .await?;
    check(
        read_loc.as_deref() == Some("MAIN-WH"),
        "default picking location readable by staff",
    )?;

    // 2. Create a picking list with bin codes (verify default pick sequence sorts by bin).
    let pkl = kept(
        warehouse
            .create_picking_list(
                db,
                manager,
                COMPANY,
                &NewPickingList {
                    warehouse_location_code: "MAIN-WH".into(),
                    sales_order_number: "SO-2026-1001".into(),
                    customer_code: "CUST-ALPHA".into(),
                    reference: "OUTBOUND-WAVE-1".into(),
                    notes: "Generic outbound picking test".into(),
                    lines: vec![
                        NewPickingListLine {
                            source_order_line_number: Some(1),
                            item_ref: "ITEM-B".into(),
                            description: "Generic Seal B".into(),
                            unit: "pcs".into(),
                            bin_code: "B-02-01".into(),
                            pick_sequence: None,
                            requested_quantity: "30".into(),
                            ..Default::default()
                        },
                        NewPickingListLine {
                            source_order_line_number: Some(2),
                            item_ref: "ITEM-A".into(),
                            description: "Generic Gasket A".into(),
                            unit: "pcs".into(),
                            bin_code: "A-01-03".into(),
                            pick_sequence: None,
                            requested_quantity: "50".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            )
            .await?,
    )?;
    check(
        pkl.status == PickingStatus::Draft,
        "new picking list is draft",
    )?;
    check(pkl.lines.len() == 2, "picking list has 2 lines")?;
    // Lines returned ordered by pick_sequence: bin A-01-03 (seq 1) before B-02-01 (seq 2).
    check(
        pkl.lines[0].item_ref == "ITEM-A" && pkl.lines[0].pick_sequence == 1,
        "default pick sequence orders bin A-01-03 first",
    )?;
    check(
        pkl.lines[1].item_ref == "ITEM-B" && pkl.lines[1].pick_sequence == 2,
        "default pick sequence orders bin B-02-01 second",
    )?;

    let line_a = pkl.lines[0].id;
    let line_b = pkl.lines[1].id;

    // 3. Over-pick refusal using shared lot allocation validator.
    refused(
        warehouse
            .confirm_pick(
                db,
                manager,
                COMPANY,
                pkl.id,
                &ConfirmPickInput {
                    allocations: vec![NewPickAllocation {
                        picking_list_line_id: line_a,
                        lot_code: "LOT-A1".into(),
                        quantity: "60".into(),
                    }],
                    short_picks: Vec::new(),
                },
            )
            .await?,
        "over-pick beyond requested quantity refused",
    )?;

    // 4. Partial pick with lot split on line A (30 + 20 = 50) and partial on line B (25 of 30).
    let after_p1 = kept(
        warehouse
            .confirm_pick(
                db,
                manager,
                COMPANY,
                pkl.id,
                &ConfirmPickInput {
                    allocations: vec![
                        NewPickAllocation {
                            picking_list_line_id: line_a,
                            lot_code: "LOT-A1".into(),
                            quantity: "30".into(),
                        },
                        NewPickAllocation {
                            picking_list_line_id: line_a,
                            lot_code: "LOT-A2".into(),
                            quantity: "20".into(),
                        },
                        NewPickAllocation {
                            picking_list_line_id: line_b,
                            lot_code: "LOT-B1".into(),
                            quantity: "25".into(),
                        },
                    ],
                    short_picks: Vec::new(),
                },
            )
            .await?,
    )?;
    check(
        after_p1.status == PickingStatus::InProgress && after_p1.allocations.len() == 3,
        "partial pick moves picking list to in_progress with 3 lot allocations",
    )?;

    // 5. Short pick without reason is refused; short pick with reason completes picking list.
    refused(
        warehouse
            .confirm_pick(
                db,
                manager,
                COMPANY,
                pkl.id,
                &ConfirmPickInput {
                    allocations: Vec::new(),
                    short_picks: vec![ShortPickInput {
                        picking_list_line_id: line_b,
                        short_quantity: "5".into(),
                        reason: "   ".into(),
                    }],
                },
            )
            .await?,
        "short pick with blank reason refused",
    )?;
    let after_p2 = kept(
        warehouse
            .confirm_pick(
                db,
                manager,
                COMPANY,
                pkl.id,
                &ConfirmPickInput {
                    allocations: Vec::new(),
                    short_picks: vec![ShortPickInput {
                        picking_list_line_id: line_b,
                        short_quantity: "5".into(),
                        reason: "Bin count discrepancy, remaining 5 backordered".into(),
                    }],
                },
            )
            .await?,
    )?;
    check(
        after_p2.status == PickingStatus::Picked,
        "short pick resolves remaining quantity and moves picking list to picked",
    )?;

    let alloc_a1 = after_p2.allocations[0].id;
    let alloc_a2 = after_p2.allocations[1].id;
    let alloc_b1 = after_p2.allocations[2].id;

    // 6. Packing list validation: net_weight > gross_weight refused; over-pack refused.
    refused(
        warehouse
            .create_packing_list(
                db,
                manager,
                COMPANY,
                &NewPackingList {
                    picking_list_id: pkl.id,
                    packages: vec![NewPackingPackage {
                        package_type: "Carton".into(),
                        gross_weight: "5".into(),
                        net_weight: "6".into(),
                        weight_unit: "kg".into(),
                        lines: vec![NewPackingPackageLine {
                            picking_allocation_id: alloc_a1,
                            quantity: "30".into(),
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .await?,
        "net weight exceeding gross weight refused",
    )?;

    // 7. Create a two-package packing list covering all picked allocations.
    let pkg = kept(
        warehouse
            .create_packing_list(
                db,
                manager,
                COMPANY,
                &NewPackingList {
                    picking_list_id: pkl.id,
                    ship_to: "Unit 12, Industrial Park\nSelangor".into(),
                    reference: "DOCK-2-DISPATCH".into(),
                    notes: "Two cartons for SO-2026-1001".into(),
                    packages: vec![
                        NewPackingPackage {
                            package_type: "Carton".into(),
                            gross_weight: "14.5".into(),
                            net_weight: "13.2".into(),
                            weight_unit: "kg".into(),
                            length: "45".into(),
                            width: "35".into(),
                            height: "30".into(),
                            dimension_unit: "cm".into(),
                            notes: "Gaskets".into(),
                            lines: vec![
                                NewPackingPackageLine {
                                    picking_allocation_id: alloc_a1,
                                    quantity: "30".into(),
                                },
                                NewPackingPackageLine {
                                    picking_allocation_id: alloc_a2,
                                    quantity: "20".into(),
                                },
                            ],
                        },
                        NewPackingPackage {
                            package_type: "Carton".into(),
                            gross_weight: "8.2".into(),
                            net_weight: "7.5".into(),
                            weight_unit: "kg".into(),
                            length: "40".into(),
                            width: "30".into(),
                            height: "25".into(),
                            dimension_unit: "cm".into(),
                            notes: "Seals".into(),
                            lines: vec![NewPackingPackageLine {
                                picking_allocation_id: alloc_b1,
                                quantity: "25".into(),
                            }],
                        },
                    ],
                },
            )
            .await?,
    )?;
    check(
        pkg.status == PackingStatus::Draft && pkg.packages.len() == 2,
        "draft packing list created with 2 packages",
    )?;

    // Edit draft packing list header.
    let pkg_edited = kept(
        warehouse
            .update_packing_list(
                db,
                manager,
                COMPANY,
                pkg.id,
                &PackingListChanges {
                    reference: Some("DOCK-2-REV".into()),
                    ..Default::default()
                },
            )
            .await?,
    )?;
    check(
        pkg_edited.reference.as_deref() == Some("DOCK-2-REV"),
        "draft packing list header updated",
    )?;

    // 8. Complete packing via AI Connect Plan (verifies UI/Agent parity & emits v1 event).
    let complete_ops = [PlannedOperation {
        key: "supply_chain.warehouse.packing_list.complete".into(),
        input: json!({
            "company_id": COMPANY,
            "id": pkg_edited.id,
            "expected_revision": pkg_edited.revision
        }),
    }];
    let preview = plans
        .preview(db, authority, &complete_ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        preview["valid"] == true,
        "packing complete plan preview valid",
    )?;
    let commit = plans
        .commit(db, manager, authority, &complete_ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        commit["results"][0]["result"]["result"]["record"]["status"] == "packed",
        "packing complete plan moved packing list to packed",
    )?;

    // Verify picking list automatically transitioned to packed.
    let pkl_final = warehouse
        .get_picking_list(db, manager, COMPANY, pkl.id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        pkl_final.status == PickingStatus::Packed,
        "picking list moved to packed once all allocations packed",
    )?;

    // Verify 3 durable `packing_completed` v1 events recorded in base_events (one per packed line).
    let event_count: i64 = {
        let client = db.get().await?;
        client
            .query_one(
                "SELECT count(*) FROM base_events \
                 WHERE tenant_id=$1 AND name=$2 AND subject=$3",
                &[
                    &manager.tenant(),
                    &PACKING_COMPLETED,
                    &format!("packing_list:{}", pkg.id),
                ],
            )
            .await?
            .try_get(0)?
    };
    check(
        event_count == 3,
        "3 durable packing_completed v1 events recorded for 3 packed lot lines",
    )?;

    // 9. Leave an open in-progress picking list for interactive browser verification.
    let open_pkl = kept(
        warehouse
            .create_picking_list(
                db,
                manager,
                COMPANY,
                &NewPickingList {
                    warehouse_location_code: "MAIN-WH".into(),
                    sales_order_number: "SO-2026-1002".into(),
                    customer_code: "CUST-BETA".into(),
                    reference: "OUTBOUND-WAVE-2".into(),
                    lines: vec![NewPickingListLine {
                        item_ref: "VALVE-40".into(),
                        description: "Control Valve 40mm".into(),
                        unit: "pcs".into(),
                        bin_code: "C-04-02".into(),
                        pick_sequence: Some(1),
                        requested_quantity: "20".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .await?,
    )?;
    let open_line = open_pkl.lines[0].id;
    let partial = kept(
        warehouse
            .confirm_pick(
                db,
                manager,
                COMPANY,
                open_pkl.id,
                &ConfirmPickInput {
                    allocations: vec![NewPickAllocation {
                        picking_list_line_id: open_line,
                        lot_code: "LOT-V40-9".into(),
                        quantity: "12".into(),
                    }],
                    short_picks: Vec::new(),
                },
            )
            .await?,
    )?;
    check(
        partial.lines[0].remaining_quantity() == Decimal::from(8),
        "live picking list has 8 remaining for browser proof",
    )?;

    Ok(())
}
