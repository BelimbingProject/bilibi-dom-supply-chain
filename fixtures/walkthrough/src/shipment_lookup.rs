//! Run with the optional fixture reader on a fresh walkthrough database.
use crate::{
    bootstrap,
    job_roles::{actor, job},
    staff_admin, COMPANY, VIEWER,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::json;
use std::collections::HashMap;

async fn update(
    live: &mut dyn LiveState<Scope, Error>,
    db: &mut Db,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Result<LiveBody> {
    live.update(LiveRequest {
        db,
        scope,
        input,
        credential: "walkthrough",
    })
    .await
}

async fn stage_orders(db: &Db, scope: &Scope) -> Result<()> {
    // Reproduce the staging tables after a backlog of confirmations, with
    // the customer we need in the oldest group and literal search punctuation.
    db.get()
        .await?
        .execute(
            "WITH staged AS (
            INSERT INTO supply_chain_warehouse_sales_orders
              (tenant_id,company_id,sales_order_id,sales_order_number,sales_order_revision,
               customer_code,part_count,parts_received)
            SELECT $1,$2,10000+n,'SO-'||lpad(n::text,4,'0'),1,
                   CASE WHEN n<=31 THEN 'Harbour_10%' ELSE 'Other' END,1,1
            FROM generate_series(1,540) n ORDER BY n
            RETURNING *
        )
        INSERT INTO supply_chain_warehouse_sales_order_lines
            (tenant_id,company_id,warehouse_sales_order_id,sales_order_id,line_number,
             event_id,event_key,item_ref,unit,ordered_quantity)
        SELECT tenant_id,company_id,id,sales_order_id,1,sales_order_id,
               'confirmed-'||sales_order_id,'FILTER','pcs',11000-sales_order_id FROM staged",
            &[&scope.tenant(), &COMPANY],
        )
        .await?;
    Ok(())
}

pub async fn run_shipment_lookup(url: &str) -> Result<()> {
    let ctx = bootstrap(url).await?;
    let mut unit = ctx.pool.open();
    let db = &mut unit;
    let scope = &ctx.manager;
    stage_orders(db, scope).await?;
    let pages = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?;
    let query = HashMap::from([
        ("tab".into(), "orders".into()),
        ("company".into(), COMPANY.to_string()),
        ("search".into(), "  HaRbOuR  ".into()),
        ("status".into(), "packed".into()),
        ("sort".into(), "open_qty".into()),
    ]);
    let mut live = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(scope),
            operation: "picking_lists",
            query: &query,
            path: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let live = &mut *live;
    let first = update(live, db, scope, LiveInput::Refresh).await?;
    assert!(!first.query.contains_key("status"));
    assert!(first.html.contains("Showing 1 to 25 of 31 results"));
    assert!(first.html.contains("SO-0001") && !first.html.contains("SO-0026"));
    assert!(first.html.contains("Showing 1 to 5 of 8 results"));
    assert!(first.html.contains("External shipments (8)"));
    assert!(first.html.contains("href=\"#external-shipments\""));
    for value in [
        "EXT-01",
        "PO-01",
        "14 pcs",
        "6 pcs",
        "SL-A · 3 pcs",
        "SL-B · 5 pcs",
        "Partly shipped",
        "Check the seal",
        "Last read",
        "Compared",
        "external order number",
    ] {
        assert!(first.html.contains(value), "missing {value}");
    }
    assert!(!first.html.contains("Filter <blue>"));
    let external = json!({"type":"external_page","page":"2"});
    let second = update(live, db, scope, LiveInput::Event(&external)).await?;
    assert!(second.html.contains("EXT-06") && second.html.contains("SO-0001"));
    let native = json!({"type":"page","page":"2"});
    let both = update(live, db, scope, LiveInput::Event(&native)).await?;
    assert!(both.html.contains("SO-0031") && both.html.contains("EXT-06"));
    assert_eq!(both.query["external_page"], "2");
    assert_eq!(both.query["page"], "2");

    let larger = json!({"type":"external_size","filters[perPage]":"10"});
    let resized = update(live, db, scope, LiveInput::Event(&larger)).await?;
    assert_eq!(resized.query["page"], "2");
    assert!(!resized.query.contains_key("external_page"));
    assert!(resized.html.contains("EXT-08") && resized.html.contains("SO-0031"));
    let mut stale = both.query.clone();
    stale.insert("page".into(), "900".into());
    stale.insert("external_page".into(), "800".into());
    let clamped = update(live, db, scope, LiveInput::Params(&stale)).await?;
    assert_eq!(clamped.query, both.query);
    assert!(clamped.html.contains("EXT-06") && clamped.html.contains("SO-0031"));

    let po = json!({"type":"filters","filters[search]":"po-07"});
    let only = update(live, db, scope, LiveInput::Event(&po)).await?;
    assert!(only.html.contains("EXT-07") && !only.html.contains("create_from_sales_order"));
    assert!(!only.html.contains("No matching orders"));
    assert!(!only.query.contains_key("page") && !only.query.contains_key("external_page"));
    let forged = json!({"type":"create_from_sales_order","key":"1:8009"});
    let refused = update(live, db, scope, LiveInput::Event(&forged)).await?;
    assert!(refused.redirect.is_none() && !refused.html.contains("picking-so-location-modal"));
    let manual = update(
        live,
        db,
        scope,
        LiveInput::Event(&json!({"type":"open_picking"})),
    )
    .await?;
    let form = manual
        .html
        .split_once("id=\"picking-list-form\"")
        .unwrap()
        .1
        .split_once("</form>")
        .unwrap()
        .0;
    assert!(!form.contains("EXT-07") && !form.contains("Harbour"));
    update(
        live,
        db,
        scope,
        LiveInput::Event(&json!({"type":"close_picking"})),
    )
    .await?;

    for (search, text) in [
        ("offline", "comparison is unavailable"),
        ("late", "out of date"),
        ("partial", "incomplete"),
    ] {
        let filter = json!({"type":"filters","filters[search]":search});
        let warning = update(live, db, scope, LiveInput::Event(&filter)).await?;
        assert!(warning.html.contains(text) && !warning.html.contains("private diagnostic"));
        assert!(!warning.html.contains("No matching orders"));
    }
    let miss = json!({"type":"filters","filters[search]":"_9%"});
    let missing = update(live, db, scope, LiveInput::Event(&miss)).await?;
    assert!(missing.html.contains("No matching orders") && missing.html.contains("Clear filters"));
    let clear = json!({"type":"clear_orders"});
    let cleared = update(live, db, scope, LiveInput::Event(&clear)).await?;
    assert!(!cleared.query.contains_key("search") && cleared.html.contains("SO-0001"));
    let restored = update(live, db, scope, LiveInput::Params(&both.query)).await?;
    assert!(restored.html.contains("SO-0031") && restored.html.contains("EXT-06"));
    let lists = update(live, db, scope, LiveInput::Params(&HashMap::new())).await?;
    assert!(
        lists.html.contains("Search picking lists") && !lists.html.contains("External shipments")
    );

    job(db, &ctx, VIEWER, "viewer", false).await?;
    job(db, &ctx, VIEWER, "staff", true).await?;
    job(db, &ctx, VIEWER, "warehouse", true).await?;
    let unlinked = actor(db, &ctx, VIEWER).await?;
    let hidden = update(live, db, &unlinked, LiveInput::Params(&query)).await?;
    assert!(!hidden.html.contains("SO-0001") && !hidden.html.contains("EXT-01"));
    staff_admin(db, &ctx.services, &unlinked, "Warehouse reader").await?;
    let worker = actor(db, &ctx, VIEWER).await?;
    let native_only = update(live, db, &worker, LiveInput::Params(&query)).await?;
    assert!(native_only.html.contains("SO-0001") && !native_only.html.contains("EXT-01"));
    assert!(!native_only.html.contains("external order number"));
    let open = json!({"type":"create_from_sales_order","key":"1:10001"});
    let pick = update(live, db, &worker, LiveInput::Event(&open)).await?;
    assert!(pick.html.contains("picking-so-location-modal") && pick.html.contains("SO-0001"));
    println!("Confirmed order lookup, comparison, paging and picking boundaries passed.");
    Ok(())
}
