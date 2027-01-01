//! End-to-end walkthrough proof for Supply Chain Warehouse SCM-WH-2:
//! outbound picking lists, lot-allocated partial/short picks, packing lists
//! with packages/weights/dimensions, durable `packing_completed` v1 event,
//! AI Connect plan parity, and live browser data seeding.
use bilibi_agent_api::plans::{PlanAuthority, PlannedOperation, Plans};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_warehouse::{
    ConfirmPickInput, NewPackingList, NewPackingPackage, NewPackingPackageLine, NewPickAllocation,
    NewPickingList, NewPickingListLine, Outcome, PackingListChanges, PackingStatus,
    PickingListChanges, PickingStatus, ShortPickInput, Warehouse, PACKING_COMPLETED,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    download::{Disposition, DownloadRequest, DownloadService},
    page::{LiveInput, LiveRequest, PageRequest, PageService},
};
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::HashMap;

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

#[allow(clippy::too_many_arguments)]
async fn stage_confirmed_sales_order(
    db: &Db,
    tenant: i64,
    company: i64,
    sales_order_id: i64,
    sales_order_number: &str,
    event_id: i64,
    item_ref: &str,
    description: &str,
    quantity: Decimal,
) -> Result<()> {
    let client = db.get().await?;
    let wso_id: i64 = client
        .query_one(
            "INSERT INTO supply_chain_warehouse_sales_orders \
             (tenant_id,company_id,sales_order_id,sales_order_number,sales_order_revision,\
              status,customer_code,part_count,parts_received) \
             VALUES($1,$2,$3,$4,1,'confirmed','CUST-PICK',1,1) RETURNING id",
            &[&tenant, &company, &sales_order_id, &sales_order_number],
        )
        .await?
        .try_get(0)?;
    let event_key = format!("walkthrough:so:{sales_order_id}:1");
    client
        .execute(
            "INSERT INTO supply_chain_warehouse_sales_order_lines \
             (tenant_id,company_id,warehouse_sales_order_id,sales_order_id,line_number,\
              event_id,event_key,item_ref,description,unit,ordered_quantity) \
             VALUES($1,$2,$3,$4,1,$5,$6,$7,$8,'pcs',$9)",
            &[
                &tenant,
                &company,
                &wso_id,
                &sales_order_id,
                &event_id,
                &event_key,
                &item_ref,
                &description,
                &quantity,
            ],
        )
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn exercise_picking_and_packing(
    services: &Services,
    db: &mut Db,
    warehouse: &Warehouse,
    plans: &Plans,
    admin: &Scope,
    manager: &Scope,
    viewer: &Scope,
    credential: &str,
    authority: &dyn PlanAuthority,
) -> Result<()> {
    // 0. Creating a picking list from a confirmed sales order before any default
    // picking location is set opens the location chooser modal (no dead end).
    check(
        warehouse
            .get_default_picking_location(db, manager, COMPANY)
            .await?
            .is_none(),
        "default picking location starts unset",
    )?;
    stage_confirmed_sales_order(
        db,
        manager.tenant(),
        COMPANY,
        999,
        "SO-2026-0999",
        900_999,
        "SEAL-99",
        "Walkthrough Seal 99",
        Decimal::from(15),
    )
    .await?;
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?;
    let empty: HashMap<String, String> = HashMap::new();
    let orders_tab = HashMap::from([("tab".to_owned(), "orders".to_owned())]);
    let mut live = pages
        .0
        .mount(PageRequest {
            db,
            operation: "picking_lists",
            scope: Some(manager),
            path: &empty,
            query: &orders_tab,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let orders_body = live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Refresh,
        })
        .await?;
    check(
        orders_body.html.contains("pick-so-999")
            && orders_body.html.contains("Create picking list")
            && orders_body
                .html
                .contains("Search orders by number or customer")
            && !orders_body.html.contains("external order number")
            && !orders_body.html.contains("External shipments"),
        "confirmed sales orders tab renders Create picking list row action",
    )?;
    let open_modal = json!({
        "type": "create_from_sales_order",
        "key": format!("{COMPANY}:999"),
    });
    let modal_body = live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&open_modal),
        })
        .await?;
    let can_configure = bilibi_company::work_keys(
        &**db.get().await?,
        manager,
        &[bilibi_supply_chain_warehouse::CONFIGURE],
    )
    .await?
    .contains(bilibi_supply_chain_warehouse::CONFIGURE);
    check(
        modal_body.redirect.is_none()
            && modal_body.html.contains("picking-so-location-modal")
            && modal_body.html.contains("Choose picking location")
            && modal_body.html.contains("SO-2026-0999")
            && modal_body.html.contains("picking-so-location-options")
            && modal_body
                .html
                .contains(&format!("/system/settings?company={COMPANY}"))
                == can_configure,
        "location chooser offers suggestions and only setup staff can change the default",
    )?;
    let submit_modal = json!({
        "type": "confirm_create_from_sales_order",
        "pick_so[warehouse_location_code]": "south-wh",
        "pick_so[save_as_default]": "false",
    });
    let created_body = live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&submit_modal),
        })
        .await?;
    let created_id: i64 = created_body
        .redirect
        .as_deref()
        .and_then(|to| to.strip_prefix("/supply-chain/picking-lists/"))
        .and_then(|raw| raw.parse().ok())
        .ok_or(Error::Internal)?;
    let from_so = warehouse
        .get_picking_list(db, manager, COMPANY, created_id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        from_so.warehouse_location_code == "SOUTH-WH"
            && from_so.sales_order_id == Some(999)
            && from_so.sales_order_number.as_deref() == Some("SO-2026-0999")
            && from_so.lines.len() == 1
            && from_so.lines[0].item_ref == "SEAL-99",
        "modal created picking list from sales order with chosen uppercase location",
    )?;
    check(
        warehouse
            .get_default_picking_location(db, manager, COMPANY)
            .await?
            .is_none(),
        "default picking location stays unset when save_as_default is false",
    )?;
    let known_locations = warehouse.list_location_codes(db, manager, COMPANY).await?;
    check(
        known_locations.iter().any(|c| c == "SOUTH-WH")
            && known_locations.iter().any(|c| c == "MAIN"),
        "list_location_codes includes picking and transfer order locations",
    )?;

    // 1. Configure default picking location and verify 1-click creation from a sales order.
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
    stage_confirmed_sales_order(
        db,
        manager.tenant(),
        COMPANY,
        1000,
        "SO-2026-1000",
        901_000,
        "GASKET-100",
        "Walkthrough Gasket 100",
        Decimal::from(10),
    )
    .await?;
    // The new order must be in the displayed native results before picking it.
    live.update(LiveRequest {
        db,
        scope: manager,
        credential,
        input: LiveInput::Refresh,
    })
    .await?;
    let one_click = json!({
        "type": "create_from_sales_order",
        "key": format!("{COMPANY}:1000"),
    });
    let one_click_body = live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&one_click),
        })
        .await?;
    let one_click_id: i64 = one_click_body
        .redirect
        .as_deref()
        .and_then(|to| to.strip_prefix("/supply-chain/picking-lists/"))
        .and_then(|raw| raw.parse().ok())
        .ok_or(Error::Internal)?;
    let from_so_default = warehouse
        .get_picking_list(db, manager, COMPANY, one_click_id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        from_so_default.warehouse_location_code == "MAIN-WH"
            && from_so_default.sales_order_id == Some(1000),
        "configured default picking location keeps 1-click sales order picking creation",
    )?;

    // Edit draft keeps the first source and sends no source on Add line.
    let split = |first: &str, second: &str| PickingListChanges {
        lines: Some(vec![
            NewPickingListLine {
                source_order_line_number: Some(1),
                item_ref: "GASKET-100".into(),
                unit: "pcs".into(),
                bin_code: "A".into(),
                requested_quantity: first.into(),
                ..Default::default()
            },
            NewPickingListLine {
                item_ref: "GASKET-100".into(),
                unit: "pcs".into(),
                bin_code: "B".into(),
                requested_quantity: second.into(),
                ..Default::default()
            },
        ]),
        ..Default::default()
    };
    refused(
        warehouse
            .update_picking_list(db, manager, COMPANY, one_click_id, &split("10", "10"))
            .await?,
        "an added row cannot double the ordered quantity",
    )?;
    let edited = kept(
        warehouse
            .update_picking_list(db, manager, COMPANY, one_click_id, &split("6", "4"))
            .await?,
    )?;
    check(
        edited.lines.len() == 2
            && edited
                .lines
                .iter()
                .all(|l| l.source_order_line_number == Some(1)),
        "both bins reserve the same sales order line",
    )?;
    refused(
        warehouse
            .create_picking_list(
                db,
                manager,
                COMPANY,
                &NewPickingList {
                    warehouse_location_code: "MAIN-WH".into(),
                    sales_order_id: Some(1000),
                    lines: vec![NewPickingListLine {
                        item_ref: "GASKET-100".into(),
                        unit: "pcs".into(),
                        requested_quantity: "1".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .await?,
        "a second list cannot reserve the same stock by omitting its source",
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

    // 6. Packing list validation: net_weight > gross_weight refused; over-pack refused;
    //    matching a delivery draft without the port mounted is refused cleanly.
    refused(
        warehouse
            .create_packing_list(
                db,
                manager,
                COMPANY,
                &NewPackingList {
                    picking_list_id: pkl.id,
                    matched_delivery_id: Some(1),
                    packages: vec![NewPackingPackage {
                        package_type: "Carton".into(),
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
        "delivery draft match without port mounted refused",
    )?;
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
                    matched_delivery_id: None,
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

    // Verify picking list PDF download renders a valid PDF and fails closed for unauthorized users.
    let picking_pdf =
        services.get::<DownloadService<Scope, Error>>("supply_chain/warehouse.picking-print")?;
    let pdf_path = HashMap::from([("id".to_owned(), pkl_final.id.to_string())]);
    let pdf = picking_pdf
        .0
        .serve(DownloadRequest {
            operation: "picking_list_pdf",
            scope: manager,
            path: &pdf_path,
            query: &empty,
            db,
        })
        .await
        .map_err(crate::warehouse::pdf_engine::named("picking list PDF"))?;
    check(
        pdf.content_type == "application/pdf"
            && pdf.disposition == Disposition::Inline
            && pdf.filename == format!("picking-list-{}.pdf", pkl_final.picking_number)
            && pdf.bytes.starts_with(b"%PDF-"),
        "picking list PDF download renders inline PDF document",
    )?;
    let denied_pdf = picking_pdf
        .0
        .serve(DownloadRequest {
            operation: "picking_list_pdf",
            scope: viewer,
            path: &pdf_path,
            query: &empty,
            db,
        })
        .await;
    check(
        matches!(denied_pdf, Err(Error::Forbidden)),
        "picking list PDF download fails closed for unauthorized viewer",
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

    // 9. Leave an open in-progress picking list for interactive browser verification
    //    (linked to Core company 1 so browser proof shows a resolved customer name).
    let open_pkl = kept(
        warehouse
            .create_picking_list(
                db,
                manager,
                COMPANY,
                &NewPickingList {
                    warehouse_location_code: "MAIN-WH".into(),
                    sales_order_number: "SO-2026-1002".into(),
                    customer_kind: "company".into(),
                    customer_id: Some(COMPANY),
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

    // 10. Verify picking detail page renders resolved customer name, compact phone
    //     table on pick lines, and opens the cancel reason box only when cancelling.
    let expected_customer: String = {
        let client = db.get().await?;
        client
            .query_one(
                "SELECT COALESCE(NULLIF(btrim(legal_name), ''), name) \
                 FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL",
                &[&manager.tenant(), &COMPANY],
            )
            .await?
            .try_get(0)?
    };
    let detail_path = HashMap::from([("id".to_owned(), open_pkl.id.to_string())]);
    let mut detail = pages
        .0
        .mount(PageRequest {
            db,
            operation: "picking_list",
            scope: Some(manager),
            path: &detail_path,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let resting = detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Refresh,
        })
        .await?;
    check(
        resting.html.contains(&expected_customer)
            && !resting.html.contains("CUST-BETA")
            && resting.html.contains("picking-lines-table-head-picked")
            && resting.html.contains("picking-lines-table-head-short")
            && resting.html.contains("cancel-picking-btn")
            && !resting.html.contains("picking-cancel-reason"),
        "picking detail shows resolved customer name, picked/short phone columns, and hides cancel reason until cancelling",
    )?;
    let open_cancel = json!({ "type": "open_cancel" });
    let cancel_open = detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&open_cancel),
        })
        .await?;
    check(
        cancel_open.html.contains("cancel-picking-dialog")
            && cancel_open.html.contains("picking-cancel-reason"),
        "open_cancel reveals cancel reason dialog",
    )?;
    let blank_cancel = json!({ "type": "confirm_cancel_picking", "reason": "   " });
    let cancel_err = detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&blank_cancel),
        })
        .await?;
    check(
        cancel_err.html.contains("cancel-picking-dialog")
            && cancel_err.html.contains("Enter a cancellation reason."),
        "blank cancel reason keeps dialog open with inline error",
    )?;
    let dismiss = json!({ "type": "dismiss" });
    let after_dismiss = detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&dismiss),
        })
        .await?;
    check(
        !after_dismiss.html.contains("picking-cancel-reason"),
        "dismiss hides cancel reason dialog again",
    )?;

    // 11. Verify phone-friendly picking line editor (no cramped <table>),
    //     searchable Platform pickers for location/item/unit/bin/lot/package fields,
    //     auto-fill on item selection, and handheld custom code scanning.
    let mut lists_live = pages
        .0
        .mount(PageRequest {
            db,
            operation: "picking_lists",
            scope: Some(manager),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Refresh,
        })
        .await?;
    let create_open = lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({"type": "open_picking"})),
        })
        .await?;
    let form = create_open
        .html
        .split_once("id=\"picking-list-form\"")
        .and_then(|(_, rest)| rest.split_once("</form>"))
        .map(|(form, _)| form)
        .ok_or(Error::Internal)?;
    let actions = form
        .split_once("data-form-actions")
        .map(|(_, actions)| actions)
        .ok_or(Error::Internal)?;
    check(
        form.contains("id=\"pick-create-line-0\"")
            && !form.contains("<table id=\"picking-list-form-lines\"")
            && form.contains("id=\"pick-create-item-0-options\"")
            && form.contains("id=\"pick-create-unit-0-options\"")
            && form.contains("id=\"pick-create-bin-0-options\"")
            && form.contains("VALVE-40")
            && form.contains("C-04-02")
            && form.contains("Sales order number")
            && form.contains("Pick sequence")
            && form.contains("Quantity")
            && !form.split(|c: char| !c.is_alphanumeric()).any(|word| word == "Seq" || word == "Qty")
            && !form.contains("Sales order ref")
            && actions.contains("sticky")
            && actions.contains("bottom-0")
            && actions.contains("id=\"save-picking-list\"")
            && actions.contains("id=\"cancel-picking-list-create\""),
        "new picking list renders responsive card lines, plain field labels, pinned save/cancel actions and Platform combobox pickers for item, unit and bin",
    )?;
    let filled = lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({
                "type": "picking_form",
                "picking[warehouse_location_code]": "__custom__:EAST-WH",
                "picking[line_0_item_ref]": "VALVE-40",
            })),
        })
        .await?;
    check(
        filled.html.contains("value=\"Control Valve 40mm\"")
            && filled.html.contains("value=\"EAST-WH\""),
        "choosing a known item auto-fills description/unit and custom location strips prefix",
    )?;
    let switched_custom = lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({
                "type": "picking_form",
                "picking[warehouse_location_code]": "EAST-WH",
                "picking[line_0_item_ref]": "__custom__:UNCATALOGUED-1",
                "picking[line_0_description]": "Control Valve 40mm",
                "picking[line_0_unit]": "pcs",
            })),
        })
        .await?;
    check(
        !switched_custom
            .html
            .contains("value=\"Control Valve 40mm\""),
        "switching to a custom scanned item clears stale auto-filled description",
    )?;
    lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({"type": "add_create_line"})),
        })
        .await?;
    let after_remove = lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({"type": "remove_create_line", "index": "1"})),
        })
        .await?;
    check(
        !after_remove.html.contains("pick-create-desc-1"),
        "remove_create_line removes line by index",
    )?;
    let saved_custom = lists_live
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({
                "type": "save_picking_list",
                "picking[warehouse_location_code]": "__custom__:EAST-WH",
                "picking[line_0_item_ref]": "__custom__:SCAN-ITEM-7",
                "picking[line_0_description]": "Scanned Item",
                "picking[line_0_unit]": "__custom__:box",
                "picking[line_0_bin_code]": "__custom__:Z-09",
                "picking[line_0_quantity]": "4",
            })),
        })
        .await?;
    let scanned_pkl_id: i64 = saved_custom
        .redirect
        .as_deref()
        .and_then(|to| to.strip_prefix("/supply-chain/picking-lists/"))
        .and_then(|raw| raw.parse().ok())
        .ok_or(Error::Internal)?;
    let scanned_pkl = warehouse
        .get_picking_list(db, manager, COMPANY, scanned_pkl_id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        scanned_pkl.warehouse_location_code == "EAST-WH"
            && scanned_pkl.lines[0].item_ref == "SCAN-ITEM-7"
            && scanned_pkl.lines[0].unit == "box"
            && scanned_pkl.lines[0].bin_code.as_deref() == Some("Z-09"),
        "scanned custom codes save cleanly without internal prefix",
    )?;
    let pick_open = detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({"type": "open_pick"})),
        })
        .await?;
    check(
        pick_open.html.contains("id=\"lot_0-options\"") && pick_open.html.contains("LOT-V40-9"),
        "confirm pick modal renders searchable lot combobox when item lots exist",
    )?;
    let custom_lot = detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({
                "type": "pick_form",
                "pick[lot_0]": "__custom__:lot-v40-9",
            })),
        })
        .await?;
    check(
        custom_lot.html.contains("value=\"lot-v40-9\""),
        "custom scanned lot code keeps its exact case when a differently cased lot exists",
    )?;
    detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential,
            input: LiveInput::Event(&json!({"type": "close_pick"})),
        })
        .await?;

    lots::exercise(services, db, warehouse, admin, manager, credential).await
}

#[path = "warehouse_lots.rs"]
mod lots;
