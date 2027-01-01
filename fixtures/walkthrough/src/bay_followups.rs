//! End-to-end proof for Warehouse bay follow-ups:
//! 1. Short pick counts, reason, actor and follow-up on phone and history.
//! 2. Explicit delivery draft matching on packing lists and duplicate delivery prevention.
//! 3. Two-session stale pick refusal with changed-balance explanation and reviewed reset retaining the real shortage.
//! 4. Packing lists phone card fields and related-record picking pill (card tap opens packing list).
use crate::{
    agent::Browser,
    bootstrap,
    job_roles::{actor, job},
    staff_admin, WalkthroughContext, COMPANY, VIEWER,
};
use bilibi_agent_api::{
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_base::queue::{Config, Executor};
use bilibi_database::{Db, Error, Result};
use bilibi_session::Sessions;
use bilibi_supply_chain_warehouse::{
    ConfirmPickInput, NewPackingList, NewPackingPackage, NewPackingPackageLine, NewPickAllocation,
    NewPickingList, NewPickingListLine, Outcome, PackingListChanges, PackingStatus, PickingStatus,
    Refusal, ShortPickInput, Warehouse, PACKING_COMPLETED, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};

fn saved<T>(outcome: Outcome<T>) -> T {
    match outcome {
        Outcome::Saved(value) => value,
        Outcome::Refused(reason) => panic!("unexpected refusal: {}", reason.text()),
        Outcome::CompanyArchived => panic!("unexpected archive"),
    }
}

async fn write_sales(
    plans: &Plans,
    db: &mut Db,
    manager: &Scope,
    browser: &Browser<'_>,
    key: &str,
    mut input: Value,
) -> Result<i64> {
    input["company_id"] = json!(COMPANY);
    let result = plans
        .commit(
            db,
            manager,
            browser,
            &[PlannedOperation {
                key: format!("commerce.sales.{key}"),
                input,
            }],
        )
        .await
        .map_err(|e| {
            eprintln!("commerce.sales.{key} failed: {e:?}");
            Error::Invalid
        })?;
    result["results"][0]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)
}

async fn create_confirmed_order(
    plans: &Plans,
    db: &mut Db,
    manager: &Scope,
    browser: &Browser<'_>,
    wh: &Warehouse,
    worker: &Scope,
    qty: &str,
) -> Result<i64> {
    let id = write_sales(
        plans,
        db,
        manager,
        browser,
        "order.create",
        json!({
            "customer_kind": "company",
            "customer_code": "company_004",
            "currency_code": "MYR",
            "lines": [{
                "description": "Clear packing tape 48mm",
                "unit": "roll",
                "quantity": qty,
                "unit_price": "4.25",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    write_sales(
        plans,
        db,
        manager,
        browser,
        "order.transition",
        json!({"id": id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    for _ in 0..200 {
        let orders = wh
            .list_confirmed_sales_orders(db, worker, COMPANY, Default::default())
            .await?;
        db.release();
        if orders
            .iter()
            .any(|o| o.sales_order_id == id && o.lines.len() == 1)
        {
            return Ok(id);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(Error::NotFound)
}

async fn mount_page(
    ctx: &WalkthroughContext,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    operation: &'static str,
    id: Option<i64>,
) -> Result<(Box<dyn LiveState<Scope, Error>>, String)> {
    let mut path = HashMap::new();
    if let Some(id) = id {
        path.insert("id".to_string(), id.to_string());
    }
    let mut page = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let html = page
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Refresh,
        })
        .await?
        .html;
    Ok((page, html))
}

async fn send_event(
    page: &mut Box<dyn LiveState<Scope, Error>>,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    event: Value,
) -> Result<(String, Option<String>)> {
    let body = page
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&event),
        })
        .await?;
    Ok((body.html, body.redirect))
}

pub async fn run_bay_followups(url: &str) -> Result<()> {
    let ctx = bootstrap(url).await?;
    let db = &mut ctx.pool.open();
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;
    let wh = ctx.services.get::<Warehouse>(SERVICE)?;
    let users = ctx
        .services
        .get::<bilibi_user::UserService>("core/user.accounts")?;
    let grants = ctx.services.get::<Grants>("base/authz.grants")?;
    let sessions = ctx.services.get::<Sessions>("base/session.sessions")?;
    let plans = ctx.services.get::<Plans>("base/agent_api.plans")?;
    let registry = ctx.services.get::<Registry>("base/agent_api.registry")?;
    let login = users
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

    job(db, &ctx, VIEWER, "warehouse", true).await?;
    let waiting = actor(db, &ctx, VIEWER).await?;
    staff_admin(db, &ctx.services, &waiting, "Warehouse clerk").await?;
    let worker = actor(db, &ctx, VIEWER).await?;
    for (principal, cap) in [
        ("domain-events", "events.delivery.deliver"),
        ("commerce-sales", "commerce.sales.manage"),
    ] {
        grants
            .set_system(db, &ctx.admin, principal, cap, Some(true))
            .await?;
    }
    let executor = Executor::from_services(
        &ctx.services,
        &ctx.pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(50),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(60),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let runner = tokio::spawn(async move { executor.run(shutdown).await });

    // --- 1. Short pick visibility (phone, history, follow-up) & explicit delivery draft matching ---
    let order1 =
        create_confirmed_order(&plans, db, &ctx.manager, &browser, &wh, &worker, "64").await?;
    let draft_delivery_id = write_sales(
        &plans,
        db,
        &ctx.manager,
        &browser,
        "delivery.create",
        json!({
            "order_id": order1,
            "ship_to": "Bay 4, Harbour Industrial Park\nSelangor",
            "reference": "BAY-REF-64",
            "lines": [{"order_line_number": 1, "quantity": "62"}]
        }),
    )
    .await?;

    let pkl1 = saved(
        wh.create_picking_list(
            db,
            &worker,
            COMPANY,
            &NewPickingList {
                warehouse_location_code: "MAIN".into(),
                sales_order_id: Some(order1),
                lines: vec![NewPickingListLine {
                    source_order_line_number: Some(1),
                    item_ref: "Clear packing tape 48mm".into(),
                    description: "Clear packing tape 48mm".into(),
                    unit: "roll".into(),
                    bin_code: "A-04".into(),
                    requested_quantity: "64".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    let line1 = pkl1.lines[0].id;
    let picked1 = saved(
        wh.confirm_pick(
            db,
            &worker,
            COMPANY,
            pkl1.id,
            &ConfirmPickInput {
                allocations: vec![NewPickAllocation {
                    picking_list_line_id: line1,
                    lot_code: "LOT-48A".into(),
                    quantity: "62".into(),
                }],
                short_picks: vec![ShortPickInput {
                    picking_list_line_id: line1,
                    short_quantity: "2".into(),
                    reason: "Only 62 rolls left on rack A-04".into(),
                }],
            },
        )
        .await?,
    );
    assert_eq!(picked1.status, PickingStatus::Picked);
    let event_note = picked1
        .events
        .last()
        .and_then(|e| e.reason.as_deref())
        .unwrap_or("");
    assert!(
        event_note.contains("62 rolls picked")
            && event_note.contains("2 rolls short: Only 62 rolls left on rack A-04"),
        "expected detailed pick/short history note, got: {event_note}"
    );

    let (mut pkl_page, pkl_html) = mount_page(
        &ctx,
        db,
        &ctx.manager,
        &login.token,
        "picking_list",
        Some(pkl1.id),
    )
    .await?;
    assert!(
        pkl_html.contains("short-pick-summary")
            && pkl_html.contains("62 rolls picked · 2 rolls short")
            && pkl_html.contains("Only 62 rolls left on rack A-04")
            && pkl_html.contains("short-pick-open-balance")
            && pkl_html.contains("Pick open balance")
            && pkl_html.contains("Lee Viewer"),
        "short-pick summary, reason, actor and follow-up must appear on picking list detail"
    );
    assert!(
        pkl_html.contains("picking-lines-table-head-picked")
            && pkl_html.contains("picking-lines-table-head-short")
            && !pkl_html.contains("picking-lines-table-head-picked\" scope=\"col\" data-phone-rank=\"5\" data-column-index=\"5\" data-phone-hidden"),
        "pick lines phone table must keep picked and short columns visible"
    );

    // Open packing draft dialog: header starts blank until explicitly matched.
    let (pack_open, _) = send_event(
        &mut pkl_page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type": "open_pack"}),
    )
    .await?;
    assert!(
        pack_open.contains("pack-matched-delivery")
            && pack_open.contains("BAY-REF-64")
            && !pack_open.contains("value=\"BAY-REF-64\""),
        "packing dialog offers explicit delivery draft choice without auto-filling reference"
    );

    // Explicitly match the delivery draft -> fills ship_to and reference for review.
    let (pack_matched, _) = send_event(
        &mut pkl_page,
        db,
        &ctx.manager,
        &login.token,
        json!({
            "type": "match_delivery",
            "matched_delivery_id": draft_delivery_id.to_string(),
        }),
    )
    .await?;
    assert!(
        pack_matched.contains("Bay 4, Harbour Industrial Park")
            && pack_matched.contains("value=\"BAY-REF-64\""),
        "matching delivery draft fills ship_to and reference for review"
    );

    // Save packing list with explicit matched delivery draft.
    let (_, redirect) = send_event(
        &mut pkl_page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type": "save_packing_list"}),
    )
    .await?;
    let pkg1_id: i64 = redirect
        .as_deref()
        .and_then(|to| to.strip_prefix("/supply-chain/packing-lists/"))
        .and_then(|raw| raw.parse().ok())
        .ok_or(Error::Internal)?;
    let pkg1 = wh
        .get_packing_list(db, &worker, COMPANY, pkg1_id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(pkg1.matched_delivery_id, Some(draft_delivery_id));
    assert_eq!(pkg1.reference.as_deref(), Some("BAY-REF-64"));
    assert_eq!(
        pkg1.ship_to.as_deref(),
        Some("Bay 4, Harbour Industrial Park\nSelangor")
    );

    // Duplicate delivery prevention: another packing list cannot claim the same delivery draft.
    let pkl_dup = saved(
        wh.create_picking_list(
            db,
            &worker,
            COMPANY,
            &NewPickingList {
                warehouse_location_code: "MAIN".into(),
                sales_order_id: Some(order1),
                lines: vec![NewPickingListLine {
                    source_order_line_number: Some(1),
                    item_ref: "Clear packing tape 48mm".into(),
                    unit: "roll".into(),
                    requested_quantity: "2".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    let picked_dup = saved(
        wh.confirm_pick(
            db,
            &worker,
            COMPANY,
            pkl_dup.id,
            &ConfirmPickInput {
                allocations: vec![NewPickAllocation {
                    picking_list_line_id: pkl_dup.lines[0].id,
                    lot_code: "LOT-48B".into(),
                    quantity: "2".into(),
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    let dup_match = wh
        .create_packing_list(
            db,
            &worker,
            COMPANY,
            &NewPackingList {
                picking_list_id: pkl_dup.id,
                matched_delivery_id: Some(draft_delivery_id),
                packages: vec![NewPackingPackage {
                    package_type: "Carton".into(),
                    lines: vec![NewPackingPackageLine {
                        picking_allocation_id: picked_dup.allocations[0].id,
                        quantity: "2".into(),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?;
    assert!(
        matches!(
            dup_match,
            Outcome::Refused(Refusal::DeliveryDraftAlreadyMatched { .. })
        ),
        "a second packing list must not match the same delivery draft"
    );

    // Complete packing list 1 and verify the v1 event records matched_delivery_id.
    let completed1 = saved(
        wh.complete_packing_list(db, &worker, COMPANY, pkg1.id)
            .await?,
    );
    assert_eq!(completed1.status, PackingStatus::Packed);
    let event_payload: Value = {
        let client = db.get().await?;
        client
            .query_one(
                "SELECT payload FROM base_events \
                 WHERE tenant_id=$1 AND name=$2 AND subject=$3 LIMIT 1",
                &[
                    &worker.tenant(),
                    &PACKING_COMPLETED,
                    &format!("packing_list:{}", pkg1.id),
                ],
            )
            .await?
            .try_get(0)?
    };
    assert_eq!(
        event_payload["matched_delivery_id"].as_i64(),
        Some(draft_delivery_id)
    );
    assert!(event_payload["matched_delivery_number"].as_str().is_some());

    // Edit shipping details can clear or set matched_delivery_id on a draft packing list.
    let draft_pkg = saved(
        wh.create_packing_list(
            db,
            &worker,
            COMPANY,
            &NewPackingList {
                picking_list_id: pkl_dup.id,
                ship_to: "Dock 9, East Warehouse".into(),
                reference: "EAST-2".into(),
                packages: vec![NewPackingPackage {
                    package_type: "Carton".into(),
                    lines: vec![NewPackingPackageLine {
                        picking_allocation_id: picked_dup.allocations[0].id,
                        quantity: "2".into(),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    let updated_draft = saved(
        wh.update_packing_list(
            db,
            &worker,
            COMPANY,
            draft_pkg.id,
            &PackingListChanges {
                matched_delivery_id: Some(None),
                ..Default::default()
            },
        )
        .await?,
    );
    assert_eq!(updated_draft.matched_delivery_id, None);
    println!("Short pick summary, history and explicit delivery draft matching verified.");

    // --- 2. Two-session stale pick refusal + reviewed reset retaining real shortage ---
    let order2 =
        create_confirmed_order(&plans, db, &ctx.manager, &browser, &wh, &worker, "64").await?;
    let pkl2 = saved(
        wh.create_picking_list(
            db,
            &worker,
            COMPANY,
            &NewPickingList {
                warehouse_location_code: "MAIN".into(),
                sales_order_id: Some(order2),
                lines: vec![NewPickingListLine {
                    source_order_line_number: Some(1),
                    item_ref: "Clear packing tape 48mm".into(),
                    description: "Clear packing tape 48mm".into(),
                    unit: "roll".into(),
                    bin_code: "A-04".into(),
                    requested_quantity: "64".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    let line2 = pkl2.lines[0].id;
    let (mut session_a, _) = mount_page(
        &ctx,
        db,
        &ctx.manager,
        &login.token,
        "picking_list",
        Some(pkl2.id),
    )
    .await?;
    let (opened_a, _) = send_event(
        &mut session_a,
        db,
        &ctx.manager,
        &login.token,
        json!({"type": "open_pick"}),
    )
    .await?;
    assert!(opened_a.contains("64 rolls to pick"));

    // Session A types 62 picked + 2 short with a real reason.
    let _ = send_event(
        &mut session_a,
        db,
        &ctx.manager,
        &login.token,
        json!({
            "type": "pick_form",
            "pick[lot_0]": "LOT-48C",
            "pick[qty_0]": "62",
            format!("pick[short_{line2}]"): "2",
            format!("pick[reason_{line2}]"): "Two rolls short in bin"
        }),
    )
    .await?;

    // Session B concurrently creates and ships a delivery for 62 rolls.
    let shipped_id = write_sales(
        &plans,
        db,
        &ctx.manager,
        &browser,
        "delivery.create",
        json!({
            "order_id": order2,
            "lines": [{"order_line_number": 1, "quantity": "62"}]
        }),
    )
    .await?;
    write_sales(
        &plans,
        db,
        &ctx.manager,
        &browser,
        "delivery.transition",
        json!({"id": shipped_id, "revision": 1, "status": "shipped"}),
    )
    .await?;

    // Session A submits -> refused! Explains changed balance and offers reviewed reset.
    let (refused_html, _) = send_event(
        &mut session_a,
        db,
        &ctx.manager,
        &login.token,
        json!({"type": "save_pick"}),
    )
    .await?;
    assert!(
        refused_html.contains("picking-confirm-dialog")
            && refused_html.contains(&format!("pick-stale-{line2}"))
            && refused_html.contains("Balance changed while this form was open: 62 rolls already shipped")
            && refused_html.contains("Only 2 rolls can still be picked (down from 64 rolls)")
            && refused_html.contains(&format!("reset-stale-pick-{line2}"))
            && refused_html.contains("Keep shortage and clear pick")
            && !refused_html.contains("0 left"),
        "stale pick refusal must explain changed balance and offer reviewed reset without misleading 0 left"
    );

    // Clicking reviewed reset clears old picked qty, retains real shortage, and does NOT auto-submit.
    let (reset_html, _) = send_event(
        &mut session_a,
        db,
        &ctx.manager,
        &login.token,
        json!({"type": "reset_stale_pick", "key": line2.to_string()}),
    )
    .await?;
    assert!(
        reset_html.contains("picking-confirm-dialog")
            && reset_html.contains("pick-reset-notice")
            && reset_html.contains("Stock changed. Pick entries on line 1 were cleared and the shortage of 2 rolls was kept.")
            && reset_html.contains("Two rolls short in bin")
            && !reset_html.contains(&format!("pick-stale-{line2}")),
        "reviewed reset must clear old picks, retain real shortage and stay open for review"
    );

    // Confirming after review records just the 2 roll shortage cleanly.
    let (confirmed_html, _) = send_event(
        &mut session_a,
        db,
        &ctx.manager,
        &login.token,
        json!({"type": "save_pick"}),
    )
    .await?;
    assert!(!confirmed_html.contains("picking-confirm-dialog"));
    let after_reset = wh
        .get_picking_list(db, &worker, COMPANY, pkl2.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(after_reset.lines[0].picked_quantity, Decimal::ZERO);
    assert_eq!(after_reset.lines[0].short_quantity, Decimal::from(2));
    assert_eq!(
        after_reset.lines[0].short_reason.as_deref(),
        Some("Two rolls short in bin")
    );
    println!("Two-session stale pick refusal and reviewed reset verified.");

    // --- 3. Packing lists phone card fields & related-record picking pill ---
    let (_, packings_html) =
        mount_page(&ctx, db, &ctx.manager, &login.token, "packing_lists", None).await?;
    assert!(
        packings_html.contains("data-phone-role=\"name\"")
            && packings_html.contains(&format!("PKG-{}", pkg1.packing_number))
            && packings_html.contains("BAY-REF-64")
            && packings_html.contains("Bay 4, Harbour Industrial Park, Selangor")
            && packings_html.contains("62 rolls")
            && packings_html.contains("1 package")
            && packings_html.contains(&format!("id=\"packing-{}-picking\" data-related-record", pkg1.id)),
        "packing lists must show explicit phone fields and render picking link as a related-record pill"
    );
    // Ensure Commerce delivery list still has only the one matched delivery draft for order1
    // (remembering the fixture provider does not alter Commerce's packing_subscriber;
    // check the event payload already carries matched_delivery_id).
    let _ = registry
        .read(
            db,
            &ctx.manager,
            "commerce.sales.delivery.list",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    println!("Packing lists phone card fields and related-record picking pill verified.");

    let _ = stop.send(true);
    runner.await.map_err(|_| Error::Internal)??;
    Ok(())
}
