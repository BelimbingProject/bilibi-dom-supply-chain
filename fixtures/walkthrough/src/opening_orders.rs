//! Opening orders: an order that finished before the company started here is
//! recorded and sent in one step by one person, publishes no order event, and
//! takes opening receipts but no normal ones. A loader calls the facade, in its
//! own transaction or not; no reviewed operation records one.
use crate::{order_line, COMPANY, TENANT};
use bilibi_agent_api::Registry;
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Db, Error, MutationBoundary};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    self as buying, ListBrowse, NewGoodsReturn, NewOpeningOrder, NewOrderLine, OrderAmendment,
    OrderStatus, Outcome, Purchasing, Refusal, ReturnLineInput,
};
use bilibi_supply_chain_receiving::{
    self as receiving, NewOpeningReceipt, NewReceipt, NewReceiptLine, Receiving,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const RECORD: &str = "supply_chain.purchasing.order.record_opening";
const RECORD_RECEIPT: &str = "supply_chain.receiving.receipt.record_opening";

fn check(holds: bool, label: &str) -> Result<()> {
    if !holds {
        return Err(format!("opening order proof: {label}").into());
    }
    println!("Opening order OK: {label}");
    Ok(())
}
fn bought<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        Outcome::Refused(reason) => Err(reason.text().into()),
        Outcome::CompanyArchived => Err("company archived".into()),
    }
}
fn kept<T>(outcome: receiving::Outcome<T>) -> Result<T> {
    match outcome {
        receiving::Outcome::Saved(value) => Ok(value),
        receiving::Outcome::Refused(reason) => Err(reason.text().into()),
        receiving::Outcome::CompanyArchived => Err("company archived".into()),
    }
}

/// Everything a refused or repeated write must leave alone.
async fn records(db: &Db) -> Result<Value> {
    Ok(db.get().await?.query_one("SELECT jsonb_build_array((SELECT count(*) FROM supply_chain_purchasing_orders),(SELECT count(*) FROM supply_chain_purchasing_order_lines),(SELECT count(*) FROM supply_chain_purchasing_order_events),(SELECT count(*) FROM supply_chain_receiving_receipts),(SELECT count(*) FROM base_events))", &[]).await?.try_get(0)?)
}
/// Every Purchasing or Receiving event about this order. Finance and stock
/// hear of orders and goods through nothing else.
async fn events(db: &Db, order: i64) -> Result<i64> {
    Ok(db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND publisher IN ('supply_chain/purchasing','supply_chain/receiving') AND (subject=$2 OR payload->>'order_id'=$3)",
            &[&TENANT, &format!("order:{order}"), &order.to_string()],
        )
        .await?
        .try_get(0)?)
}

async fn page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
    path: HashMap<String, String>,
) -> Result<String> {
    let pages = services
        .get::<PageService<Scope, bilibi_database::Error>>("supply_chain/purchasing.pages")?;
    // The list needs its company; the record page finds its own.
    let query = if path.is_empty() {
        HashMap::from([("company".into(), COMPANY.to_string())])
    } else {
        HashMap::new()
    };
    Ok(pages
        .0
        .render(PageRequest {
            operation,
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
            db,
        })
        .await?
        .html)
}

pub(super) async fn run(db: &mut Db, services: &Services, admin: &Scope) -> Result<()> {
    let p = services.get::<Purchasing>(buying::SERVICE)?;
    let r = services.get::<Receiving>(receiving::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let login = services
        .get::<bilibi_user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let manager = sessions.check(&**db.get().await?, &login.token).await?;
    let manager = &manager;
    let supplier = p
        .list_suppliers(db, manager, COMPANY, true)
        .await?
        .first()
        .map(|s| s.id)
        .ok_or("no active supplier")?;
    let order = |reference: &str, lines: Vec<NewOrderLine>| NewOpeningOrder {
        opening_reference: reference.into(),
        supplier_id: Some(supplier),
        currency_code: "MYR".into(),
        reference: "Finished order".into(),
        expected_on: "2024-02-01".into(),
        lines,
        ..NewOpeningOrder::default()
    };
    let steel = |quantity: &str| order_line("Finished steel", quantity, "unit", "4.50", None);

    let staff = db.get().await?.query_one("SELECT count(*) FILTER (WHERE rc.capability=$1), count(*) FILTER (WHERE rc.capability=$2) FROM roles r JOIN role_capabilities rc ON rc.role_id=r.id WHERE r.tenant_id=$3 AND r.code='staff'", &[&buying::APPROVE_ORDERS, &buying::RECORD_OPENING_ORDERS, &TENANT]).await?;
    check(
        staff.try_get::<_, i64>(0)? == 1 && staff.try_get::<_, i64>(1)? == 0,
        "the Staff role approves orders and cannot record opening orders",
    )?;
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            buying::RECORD_OPENING_ORDERS,
            Some(Direct::Deny),
        )
        .await?;
    let before = records(db).await?;
    let facade = p
        .record_opening_order(db, manager, COMPANY, &order("OLD-PO-1", vec![steel("10")]))
        .await;
    let loaded = {
        let mut tx = mutations
            .begin(db.get_mut().await?, manager.mutation_context("proof.load"))
            .await?;
        p.record_opening_order_in(
            &mut tx,
            manager,
            COMPANY,
            &order("OLD-PO-1", vec![steel("10")]),
        )
        .await
    };
    check(
        matches!(facade, Err(Error::Forbidden))
            && matches!(loaded, Err(Error::Forbidden))
            && records(db).await? == before,
        "a user without the capability is refused at both doors and nothing is written",
    )?;
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            buying::RECORD_OPENING_ORDERS,
            None,
        )
        .await?;
    let unpriced = order_line("Finished steel", "10", "unit", "", None);
    for (input, text, label) in [
        (order(" ", vec![steel("10")]), "blank", "no reference"),
        (order("OLD-PO-1", vec![]), "line", "no line"),
        (order("OLD-PO-1", vec![unpriced]), "blank", "no unit price"),
        (
            order("OLD-PO-1", vec![steel("1_0")]),
            "invalid",
            "underscore quantity",
        ),
    ] {
        let outcome = p.record_opening_order(db, manager, COMPANY, &input).await?;
        let refused = matches!(&outcome, Outcome::Refused(reason) if reason.text().contains(text));
        check(refused, &format!("refused: {label}"))?;
    }
    check(
        records(db).await? == before,
        "refused opening orders write nothing",
    )?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    for key in [RECORD, RECORD_RECEIPT] {
        let known = registry.describe(&**db.get().await?, manager, key).await;
        check(
            matches!(known, Err(bilibi_agent_api::Error::UnknownOperation)),
            &format!("no operation {key} exists for an AI connection"),
        )?;
    }

    // A loader saves the order and its receipt with its own record or not at
    // all: both doors join its transaction and leave the commit to it.
    {
        let mut tx = mutations
            .begin(db.get_mut().await?, manager.mutation_context("proof.load"))
            .await?;
        let new = order("OLD-PO-1", vec![steel("10")]);
        let loaded = bought(
            p.record_opening_order_in(&mut tx, manager, COMPANY, &new)
                .await?,
        )?
        .order;
        let receipt = NewOpeningReceipt {
            reference: "OLD-GR-1".into(),
            receipt: NewReceipt {
                order_id: loaded.id,
                received_on: Some("2024-03-15".into()),
                lines: vec![NewReceiptLine {
                    order_line_id: loaded.lines[0].id,
                    received_quantity: "4".into(),
                    ..NewReceiptLine::default()
                }],
                ..NewReceipt::default()
            },
        };
        let receipt = kept(
            r.record_opening_receipt_in(&mut tx, manager, COMPANY, &receipt)
                .await?,
        )?;
        let on_order = p
            .get_order_on(tx.sql(), manager, COMPANY, loaded.id)
            .await?
            .ok_or("loaded order missing")?;
        check(
            receipt.receipt.opening && on_order.lines[0].received_quantity == Decimal::from(4),
            "one transaction holds an order and its receipt",
        )?;
        tx.rollback().await?;
    }
    check(
        records(db).await? == before,
        "a loader that rolls back leaves neither",
    )?;
    let saved = bought(
        p.record_opening_order(db, manager, COMPANY, &order("OLD-PO-1", vec![steel("10")]))
            .await?,
    )?;
    let id = saved.order.id;
    let recorded = p
        .get_order(db, manager, COMPANY, id)
        .await?
        .ok_or("opening order missing")?;
    check(
        !saved.already_recorded
            && recorded.opening
            && recorded.status == OrderStatus::Sent
            && recorded.opening_reference.as_deref() == Some("OLD-PO-1"),
        "one call records the order as sent",
    )?;
    check(
        recorded.events.len() == 4
            && recorded
                .events
                .iter()
                .all(|event| event.actor_user_id == manager.user()),
        "history names the one person who recorded it",
    )?;
    check(
        events(db, id).await? == 0,
        "no order event exists, so Finance has no order to match a bill on",
    )?;

    let before = records(db).await?;
    let again = bought(
        p.record_opening_order(
            db,
            manager,
            COMPANY,
            &order("OLD-PO-1", vec![steel("10.0")]),
        )
        .await?,
    )?;
    check(
        again.order.id == id && again.already_recorded && records(db).await? == before,
        "a rerun returns the same order and writes nothing",
    )?;
    let changed = p
        .record_opening_order(db, manager, COMPANY, &order("OLD-PO-1", vec![steel("11")]))
        .await?;
    check(
        matches!(changed, Outcome::Refused(Refusal::OpeningReferenceUsed(number)) if number == recorded.order_number),
        "the same reference with another quantity is refused",
    )?;
    let mut bad_weight = steel("10");
    bad_weight.unit_weight = "5 kg".into();
    let bad_weight = p
        .record_opening_order(db, manager, COMPANY, &order("OLD-PO-1", vec![bad_weight]))
        .await?;
    let underscore = p
        .record_opening_order(db, manager, COMPANY, &order("OLD-PO-1", vec![steel("1_0")]))
        .await?;
    check(
        matches!(bad_weight, Outcome::Refused(Refusal::OpeningReferenceUsed(number)) if number == recorded.order_number)
            && matches!(underscore, Outcome::Refused(Refusal::OpeningReferenceUsed(number)) if number == recorded.order_number),
        "a rerun with an invalid unit weight or underscore quantity is refused",
    )?;

    // No everyday work: it is not amended, received normally or chased.
    let line = recorded.lines[0].id;
    let amended = p
        .amend_order(
            db,
            manager,
            COMPANY,
            id,
            &OrderAmendment {
                reason: "Change".into(),
                notes: Some("Changed".into()),
                ..OrderAmendment::default()
            },
        )
        .await?;
    check(
        matches!(amended, Outcome::Refused(Refusal::OpeningOrder)),
        "an opening order is not amended",
    )?;
    let receipt = |received_on: &str, quantity: &str| NewReceipt {
        order_id: id,
        received_on: Some(received_on.into()),
        lines: vec![NewReceiptLine {
            order_line_id: line,
            received_quantity: quantity.into(),
            ..NewReceiptLine::default()
        }],
        ..NewReceipt::default()
    };
    let normal = r
        .create_receipt(db, manager, COMPANY, &receipt("2026-01-05", "1"))
        .await?;
    check(
        matches!(
            normal,
            receiving::Outcome::Refused(receiving::Refusal::OpeningOrder)
        ),
        "a normal receipt is refused, because it would add stock twice",
    )?;
    let choices = p
        .receivable_orders(db, manager, &[COMPANY], "Finished order", 50)
        .await?;
    let browse = |search: &str| ListBrowse {
        search: search.into(),
        sort: "number".into(),
        descending: true,
        offset: 0,
        limit: 100,
    };
    let today = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    let overdue = p
        .browse_orders(db, manager, &[COMPANY], None, Some(today), &browse(""))
        .await?;
    let found = p
        .browse_orders(db, manager, &[COMPANY], None, None, &browse("OLD-PO-1"))
        .await?;
    check(
        choices.is_empty()
            && !recorded.is_overdue_on(today)
            && overdue.rows.iter().all(|row| row.id != id),
        "the receive form does not offer it and it is never overdue",
    )?;
    check(
        found.rows.len() == 1 && found.rows[0].id == id,
        "the order list finds it by the opening reference",
    )?;

    // Even with company tolerance at 0%, an opening order takes up to twice its
    // ordered quantity, and refuses more than twice.
    kept(r.configure(db, manager, COMPANY, "0").await?)?;
    let opening = |reference: &str, received_on: &str, quantity: &str| NewOpeningReceipt {
        reference: reference.into(),
        receipt: receipt(received_on, quantity),
    };
    let over_twice = r
        .record_opening_receipt(
            db,
            manager,
            COMPANY,
            &opening("OLD-GR-OVER", "2024-03-15", "20.0001"),
        )
        .await?;
    check(
        matches!(&over_twice, receiving::Outcome::Refused(reason) if reason.text().contains("left to receive")),
        "an opening receipt over twice the ordered quantity is refused",
    )?;
    for (reference, day, quantity) in [
        ("OLD-GR-1", "2024-03-15", "4"),
        ("OLD-GR-2", "2024-04-02", "9"),
    ] {
        kept(
            r.record_opening_receipt(db, manager, COMPANY, &opening(reference, day, quantity))
                .await?,
        )?;
    }
    let received = p
        .get_order(db, manager, COMPANY, id)
        .await?
        .ok_or("opening order missing")?;
    check(
        received.status == OrderStatus::Closed
            && received.lines[0].received_quantity == Decimal::from(13)
            && events(db, id).await? == 0,
        "opening receipts over the ordered quantity close it, still with no event",
    )?;
    let returned = p
        .create_return(
            db,
            manager,
            COMPANY,
            &NewGoodsReturn {
                order_id: Some(id),
                reason: "Damaged".into(),
                lines: vec![ReturnLineInput {
                    order_line_id: line,
                    quantity: "1".into(),
                }],
            },
        )
        .await?;
    check(
        matches!(returned, Outcome::Refused(Refusal::OpeningOrder)),
        "a purchase return against an opening order is refused",
    )?;
    let before = records(db).await?;
    let rerun = bought(
        p.record_opening_order(db, manager, COMPANY, &order("OLD-PO-1", vec![steel("10")]))
            .await?,
    )?;
    check(
        rerun.already_recorded && rerun.order.id == id && records(db).await? == before,
        "a rerun also answers after the order closed",
    )?;

    let list = page(db, services, manager, "orders", HashMap::new()).await?;
    let detail = page(
        db,
        services,
        manager,
        "order",
        HashMap::from([("id".into(), id.to_string())]),
    )
    .await?;
    let history = detail
        .split_once("id=\"order-events\"")
        .ok_or("no History table")?
        .1;
    let mut bare = order("OLD-PO-2", vec![steel("1")]);
    bare.reference = String::new();
    bought(p.record_opening_order(db, manager, COMPANY, &bare).await?)?;
    let listed = page(db, services, manager, "orders", HashMap::new()).await?;
    check(
        listed.contains("OLD-PO-2") && !list.contains("OLD-PO-2"),
        "the list shows the opening reference of an order without a reference",
    )?;
    let header = detail
        .split_once("id=\"order-facts\"")
        .ok_or("no order facts")?
        .0;
    check(
        header.contains("Opening order"),
        "the header of the order page says Opening order",
    )?;
    check(
        list.contains("Opening order")
            && detail.contains("Opening reference")
            && detail.contains("OLD-PO-1")
            && !detail.contains("id=\"order-amend\"")
            && !detail.contains("id=\"order-return-goods\"")
            && history.contains("Opening order"),
        "the list, the order page and History say Opening order",
    )?;
    let client = bilibi_walkthrough_fixture::checking().await?;
    check(
        client
            .execute(
                "UPDATE supply_chain_purchasing_orders SET opening=false,opening_reference=NULL WHERE id=$1",
                &[&id],
            )
            .await
            .is_err(),
        "PostgreSQL keeps the opening mark and reference",
    )?;
    println!("Opening orders: open /supply-chain/purchase-orders/{id} as manager@example.test.");
    Ok(())
}
