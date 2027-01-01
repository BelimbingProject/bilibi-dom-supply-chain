//! Exercise the real Commerce contracts, confirmation events, packing handoff
//! and delivery transitions without a build dependency on Commerce.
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
use bilibi_ports::{PortError, Ports};
use bilibi_session::Sessions;
use bilibi_supply_chain_warehouse::{
    ConfirmPickInput, NewPackingList, NewPackingPackage, NewPackingPackageLine, NewPickAllocation,
    NewPickingList, NewPickingListLine, Outcome, PickingListChanges, PickingStatus, Refusal,
    Warehouse, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};

fn saved<T>(outcome: Outcome<T>) -> T {
    match outcome {
        Outcome::Saved(value) => value,
        Outcome::Refused(reason) => panic!("{}", reason.text()),
        Outcome::CompanyArchived => panic!("unexpected archive"),
    }
}

struct Sales<'a> {
    manager: &'a Scope,
    plans: &'a Plans,
    browser: Browser<'a>,
}

impl Sales<'_> {
    async fn write(&self, db: &mut Db, key: &str, mut input: Value) -> Result<i64> {
        input["company_id"] = json!(COMPANY);
        let result = self
            .plans
            .commit(
                db,
                self.manager,
                &self.browser,
                &[PlannedOperation {
                    key: format!("commerce.sales.{key}"),
                    input,
                }],
            )
            .await
            .map_err(|e| {
                eprintln!("{key} failed: {e:?}");
                Error::Invalid
            })?;
        result["results"][0]["result"]["result"]["id"]
            .as_i64()
            .ok_or(Error::Invalid)
    }

    async fn order(&self, db: &mut Db, wh: &Warehouse, worker: &Scope) -> Result<i64> {
        let item = |name: &str, unit: &str, qty: &str| {
            json!({
                "description":name,"unit":unit,"quantity":qty,
                "unit_price":"2","tax_code":"ZERO","tax_rate":"0"
            })
        };
        let id = self
            .write(
                db,
                "order.create",
                json!({
                    "customer_kind":"company","customer_code":"company_004","currency_code":"MYR",
                    "lines":[item("Brackets","pcs","10"),item("Washers","box","5")]
                }),
            )
            .await?;
        self.write(
            db,
            "order.transition",
            json!({"id":id,"revision":1,"status":"confirmed"}),
        )
        .await?;
        for _ in 0..200 {
            let orders = wh
                .list_confirmed_sales_orders(db, worker, COMPANY, Default::default())
                .await?;
            db.release();
            if orders
                .iter()
                .any(|o| o.sales_order_id == id && o.lines.len() == 2)
            {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(Error::NotFound)
    }

    async fn ship(&self, db: &mut Db, id: i64) -> Result<()> {
        self.write(
            db,
            "delivery.transition",
            json!({"id":id,"revision":1,"status":"shipped"}),
        )
        .await?;
        Ok(())
    }
}

fn draft(order: i64, lines: Vec<NewPickingListLine>) -> NewPickingList {
    NewPickingList {
        sales_order_id: Some(order),
        warehouse_location_code: "EAST".into(),
        lines,
        ..Default::default()
    }
}

fn line(n: i32, qty: &str) -> NewPickingListLine {
    let (item, unit, bin) = if n == 1 {
        ("Brackets", "pcs", "A-12")
    } else {
        ("Washers", "box", "")
    };
    NewPickingListLine {
        source_order_line_number: Some(n),
        item_ref: item.into(),
        unit: unit.into(),
        bin_code: bin.into(),
        requested_quantity: qty.into(),
        ..Default::default()
    }
}

fn pick(id: i64, qty: &str) -> ConfirmPickInput {
    ConfirmPickInput {
        allocations: vec![NewPickAllocation {
            picking_list_line_id: id,
            quantity: qty.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

async fn queue(ctx: &WalkthroughContext, db: &mut Db, worker: &Scope) -> Result<String> {
    Ok(ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?
        .0
        .render(PageRequest {
            db,
            operation: "picking_lists",
            scope: Some(worker),
            path: &HashMap::new(),
            query: &HashMap::from([("tab".to_string(), "orders".to_string())]),
            body: &[],
            framed: false,
        })
        .await?
        .html)
}

async fn open_picking_page(
    ctx: &WalkthroughContext,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    id: i64,
) -> Result<(Box<dyn LiveState<Scope, Error>>, String)> {
    let mut page = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?
        .0
        .mount(PageRequest {
            db,
            operation: "picking_list",
            scope: Some(scope),
            path: &HashMap::from([("id".to_string(), id.to_string())]),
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

async fn live_event(
    page: &mut Box<dyn LiveState<Scope, Error>>,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    event: Value,
) -> Result<String> {
    Ok(page
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&event),
        })
        .await?
        .html)
}

pub async fn run_shipped_lines(url: &str) -> Result<()> {
    let ctx = bootstrap(url).await?;
    let db = &mut ctx.pool.open();
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;
    let wh = ctx.services.get::<Warehouse>(SERVICE)?;
    let users = ctx
        .services
        .get::<bilibi_user::UserService>("core/user.accounts")?;
    let registry = ctx.services.get::<Registry>("base/agent_api.registry")?;
    let grants = ctx.services.get::<Grants>("base/authz.grants")?;
    let sessions = ctx.services.get::<Sessions>("base/session.sessions")?;
    let plans = ctx.services.get::<Plans>("base/agent_api.plans")?;
    let login = users
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let sales = Sales {
        manager: &ctx.manager,
        plans: &plans,
        browser: Browser {
            sessions: &sessions,
            token: &login.token,
        },
    };
    job(db, &ctx, VIEWER, "warehouse", true).await?;
    let waiting = actor(db, &ctx, VIEWER).await?;
    assert!(matches!(
        wh.list_confirmed_sales_orders(db, &waiting, COMPANY, Default::default())
            .await,
        Err(Error::Forbidden)
    ));
    staff_admin(db, &ctx.services, &waiting, "Warehouse member").await?;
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
    let order = sales.order(db, &wh, &worker).await?;
    let initial = queue(&ctx, db, &worker).await?;
    assert!(initial.contains("5 boxes") && initial.contains("10 pcs"));
    assert!(registry
        .read(
            db,
            &worker,
            "commerce.sales.order.get",
            &json!({"company_id":COMPANY,"id":order})
        )
        .await
        .is_err());

    // A real packing list creates a linked Commerce draft. Dispatching it
    // must not consume a second three pieces.
    let list = saved(
        wh.create_picking_list(db, &worker, COMPANY, &draft(order, vec![line(1, "3")]))
            .await?,
    );
    let picked = saved(
        wh.confirm_pick(db, &worker, COMPANY, list.id, &pick(list.lines[0].id, "3"))
            .await?,
    );
    let packed = saved(
        wh.create_packing_list(
            db,
            &worker,
            COMPANY,
            &NewPackingList {
                picking_list_id: list.id,
                packages: vec![NewPackingPackage {
                    package_type: "Carton".into(),
                    lines: vec![NewPackingPackageLine {
                        picking_allocation_id: picked.allocations[0].id,
                        quantity: "3".into(),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    saved(
        wh.complete_packing_list(db, &worker, COMPANY, packed.id)
            .await?,
    );
    let mut linked = None;
    for _ in 0..200 {
        let response = registry
            .read(
                db,
                &ctx.manager,
                "commerce.sales.delivery.list",
                &json!({"company_id":COMPANY}),
            )
            .await
            .map_err(|_| Error::Internal)?;
        db.release();
        if let Some(id) = response["result"]["items"][0]["id"].as_i64() {
            linked = Some(id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    sales.ship(db, linked.ok_or(Error::NotFound)?).await?;
    let html = queue(&ctx, db, &worker).await?;
    assert!(html.contains("7 pcs") && html.contains("5 boxes"));
    // A staff member with a desk but no picking role and a picker with a
    // second desk outside the company grant must both be refused by the port.
    users.set_desk(db, &ctx.admin, COMPANY, 7, true).await?;
    users
        .set_desk(db, &ctx.admin, crate::OTHER_COMPANY, VIEWER, true)
        .await?;
    let staff = actor(db, &ctx, 7).await?;
    let picker = actor(db, &ctx, VIEWER).await?;
    let ports = ctx.services.get::<Ports>(bilibi_ports::SERVICE)?;
    let request =
        |company: i64| json!({"company_id":company,"lines":[{"order_id":order,"line_number":1}]});
    for (scope, company) in [(&staff, COMPANY), (&picker, crate::OTHER_COMPANY)] {
        let result = ports
            .call::<_, Value>(
                &**db.get().await?,
                scope,
                "commerce/sales.shipped_lines",
                &request(company),
            )
            .await;
        assert!(matches!(result, Err(PortError::Refused(Error::Forbidden))));
    }
    let other: Value = ports
        .call(
            &**db.get().await?,
            &ctx.manager,
            "commerce/sales.shipped_lines",
            &request(crate::OTHER_COMPANY),
        )
        .await
        .map_err(|_| Error::Internal)?;
    assert_eq!(other, json!([]));
    println!("Only staff with picking access at the selling company see shipment quantities.");
    println!("The packed shipment counts once.");

    let manual = sales
        .write(
            db,
            "delivery.create",
            json!({"order_id":order,"lines":[
                {"order_line_number":1,"quantity":"2.5"},{"order_line_number":2,"quantity":"5"}
            ]}),
        )
        .await?;
    assert!(queue(&ctx, db, &worker).await?.contains("7 pcs"));
    sales.ship(db, manual).await?;
    let html = queue(&ctx, db, &worker).await?;
    assert!(html.contains("4.5 pcs") && !html.contains("5 boxes"));
    for request in [line(1, "5"), line(2, "1")] {
        assert!(matches!(
            wh.create_picking_list(db, &worker, COMPANY, &draft(order, vec![request]))
                .await?,
            Outcome::Refused(_)
        ));
    }
    sales
        .write(
            db,
            "delivery.transition",
            json!({"id":manual,"revision":2,"status":"delivered"}),
        )
        .await?;
    assert!(queue(&ctx, db, &worker).await?.contains("4.5 pcs"));
    let stale = saved(
        wh.create_picking_list(db, &worker, COMPANY, &draft(order, vec![]))
            .await?,
    );
    assert_eq!(stale.lines.len(), 1);
    assert_eq!(
        stale.lines[0].requested_quantity,
        rust_decimal::Decimal::new(45, 1)
    );
    let last = sales
        .write(
            db,
            "delivery.create",
            json!({"order_id":order,"lines":[{"order_line_number":1,"quantity":"1.5"}]}),
        )
        .await?;
    sales.ship(db, last).await?;
    let reduced = wh
        .get_picking_list(db, &worker, COMPANY, stale.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(
        reduced.lines[0].remaining_quantity(),
        rust_decimal::Decimal::from(3)
    );
    assert!(matches!(
        wh.confirm_pick(
            db,
            &worker,
            COMPANY,
            stale.id,
            &pick(stale.lines[0].id, "3.5")
        )
        .await?,
        Outcome::Refused(_)
    ));
    assert!(matches!(
        wh.update_picking_list(
            db,
            &worker,
            COMPANY,
            stale.id,
            &PickingListChanges {
                notes: Some("Check stock".into()),
                ..Default::default()
            }
        )
        .await?,
        Outcome::Refused(_)
    ));
    sales
        .write(
            db,
            "delivery.transition",
            json!({"id":last,"revision":2,"status":"cancelled","reason":"Shipment held"}),
        )
        .await?;
    let restored = wh
        .get_picking_list(db, &worker, COMPANY, stale.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(
        restored.lines[0].remaining_quantity(),
        rust_decimal::Decimal::new(45, 1)
    );
    let replacement = sales
        .write(db, "delivery.create", json!({"order_id":order}))
        .await?;
    sales.ship(db, replacement).await?;
    let sheet = wh
        .get_picking_list(db, &worker, COMPANY, stale.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert!(sheet.lines[0].remaining_quantity().is_zero());
    assert!(matches!(
        wh.update_picking_list(
            db,
            &worker,
            COMPANY,
            stale.id,
            &PickingListChanges {
                lines: Some(vec![line(1, "1")]),
                ..Default::default()
            }
        )
        .await?,
        Outcome::Refused(_)
    ));
    assert!(matches!(
        wh.confirm_pick(
            db,
            &worker,
            COMPANY,
            stale.id,
            &pick(stale.lines[0].id, "1")
        )
        .await?,
        Outcome::Refused(_)
    ));
    saved(
        wh.cancel_picking_list(db, &worker, COMPANY, stale.id, "Shipped separately")
            .await?,
    );
    assert!(!queue(&ctx, db, &worker)
        .await?
        .contains(&format!("pick-so-{order}")));
    assert!(wh
        .list_confirmed_sales_orders(db, &worker, COMPANY, Default::default())
        .await?
        .is_empty());
    assert!(matches!(
        wh.create_picking_list(db, &worker, COMPANY, &draft(order, vec![]))
            .await?,
        Outcome::Refused(_)
    ));
    println!(
        "Only the partial balance was offered. No new, edited or confirmed pick after shipping."
    );

    let stuck_order = sales.order(db, &wh, &worker).await?;
    let stuck = saved(
        wh.create_picking_list(
            db,
            &worker,
            COMPANY,
            &draft(stuck_order, vec![line(1, "10")]),
        )
        .await?,
    );
    let stuck_line = stuck.lines[0].id;
    let stuck_picked = saved(
        wh.confirm_pick(db, &worker, COMPANY, stuck.id, &pick(stuck_line, "3"))
            .await?,
    );
    let stuck_pack = saved(
        wh.create_packing_list(
            db,
            &worker,
            COMPANY,
            &NewPackingList {
                picking_list_id: stuck.id,
                packages: vec![NewPackingPackage {
                    package_type: "Carton".into(),
                    lines: vec![NewPackingPackageLine {
                        picking_allocation_id: stuck_picked.allocations[0].id,
                        quantity: "3".into(),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?,
    );
    saved(
        wh.complete_packing_list(db, &worker, COMPANY, stuck_pack.id)
            .await?,
    );
    assert!(matches!(
        wh.cancel_picking_list(db, &worker, COMPANY, stuck.id, "Already shipped")
            .await?,
        Outcome::Refused(Refusal::ActivePackingListExists)
    ));
    let manual_rest = sales
        .write(
            db,
            "delivery.create",
            json!({"order_id":stuck_order,"lines":[{"order_line_number":1,"quantity":"7"}]}),
        )
        .await?;
    sales.ship(db, manual_rest).await?;
    let (mut page, detail) =
        open_picking_page(&ctx, db, &ctx.manager, &login.token, stuck.id).await?;
    assert!(detail.contains("confirm-pick-btn"));
    let opened = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type":"open_pick"}),
    )
    .await?;
    assert!(
        opened.contains("picking-confirm-dialog")
            && opened.contains("0 pcs to pick · 7 already shipped · 7 left")
            && opened.contains("Already shipped")
            && !opened.contains(&format!("add-pick-row-{stuck_line}"))
    );
    let filled = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({
            "type":"pick_form",
            format!("pick[short_{stuck_line}]"):"7",
            format!("pick[reason_{stuck_line}]"):"Already shipped"
        }),
    )
    .await?;
    assert!(filled.contains("7 short · 0 left") && !filled.contains("Reduce "));
    let saved_page = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type":"save_pick"}),
    )
    .await?;
    assert!(!saved_page.contains("picking-confirm-dialog"));
    let closed = wh
        .get_picking_list(db, &worker, COMPANY, stuck.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(closed.status, PickingStatus::Packed);
    assert_eq!(closed.lines[0].short_quantity, Decimal::from(7));
    assert_eq!(
        closed.lines[0].short_reason.as_deref(),
        Some("Already shipped")
    );

    let partial = saved(
        wh.create_picking_list(
            db,
            &worker,
            COMPANY,
            &draft(stuck_order, vec![line(2, "5")]),
        )
        .await?,
    );
    let partial_line = partial.lines[0].id;
    let manual_part = sales
        .write(
            db,
            "delivery.create",
            json!({"order_id":stuck_order,"lines":[{"order_line_number":2,"quantity":"2"}]}),
        )
        .await?;
    sales.ship(db, manual_part).await?;
    let (mut page, detail) =
        open_picking_page(&ctx, db, &ctx.manager, &login.token, partial.id).await?;
    assert!(detail.contains("confirm-pick-btn"));
    let opened = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type":"open_pick"}),
    )
    .await?;
    assert!(
        opened.contains("3 boxes to pick · 2 already shipped · 0 assigned · 5 left")
            && opened.contains(&format!("add-pick-row-{partial_line}"))
    );
    let over = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type":"pick_form","pick[qty_0]":"4"}),
    )
    .await?;
    assert!(over.contains("Only 3 boxes unshipped to pick"));
    let refused = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type":"save_pick"}),
    )
    .await?;
    assert!(refused.contains("picking-confirm-dialog"));
    let balanced = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({
            "type":"pick_form",
            "pick[qty_0]":"3",
            format!("pick[short_{partial_line}]"):"2",
            format!("pick[reason_{partial_line}]"):"Already shipped"
        }),
    )
    .await?;
    assert!(balanced.contains("3 assigned · 2 short · 0 left") && !balanced.contains("Reduce "));
    let saved_partial = live_event(
        &mut page,
        db,
        &ctx.manager,
        &login.token,
        json!({"type":"save_pick"}),
    )
    .await?;
    assert!(!saved_partial.contains("picking-confirm-dialog"));
    let finished = wh
        .get_picking_list(db, &worker, COMPANY, partial.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(finished.status, PickingStatus::Picked);
    assert_eq!(finished.lines[0].picked_quantity, Decimal::from(3));
    assert_eq!(finished.lines[0].short_quantity, Decimal::from(2));
    assert_eq!(
        finished.lines[0].short_reason.as_deref(),
        Some("Already shipped")
    );

    // Leave a mixed-unit order and a partly picked sheet for browser checks.
    let next = sales.order(db, &wh, &worker).await?;
    let mixed = saved(
        wh.create_picking_list(
            db,
            &worker,
            COMPANY,
            &draft(next, vec![line(1, "6"), line(2, "2")]),
        )
        .await?,
    );
    let first = mixed
        .lines
        .iter()
        .find(|l| l.source_order_line_number == Some(1))
        .ok_or(Error::Invalid)?;
    saved(
        wh.confirm_pick(db, &worker, COMPANY, mixed.id, &pick(first.id, "2"))
            .await?,
    );
    let page = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?
        .0
        .render(PageRequest {
            db,
            operation: "picking_lists",
            scope: Some(&worker),
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?;
    assert!(page.html.contains("0 / 2 boxes") && page.html.contains("2 / 6 pcs"));
    println!("Mixed units on picking list {}", mixed.id);
    let _ = stop.send(true);
    runner.await.map_err(|_| Error::Internal)??;
    Ok(())
}
