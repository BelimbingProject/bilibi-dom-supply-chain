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
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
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

fn next_due_fact(html: &str) -> Option<&str> {
    html.split_once("id=\"order-facts\"")
        .and_then(|(_, facts)| facts.split_once("Next due"))
        .and_then(|(_, rest)| rest.split_once("From request"))
        .map(|(slot, _)| slot)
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
    let steel = |quantity: &str| NewOrderLine {
        requested_on: Some("2024-02-05".into()),
        confirmed_on: Some("2024-02-08".into()),
        ..order_line("Finished steel", quantity, "unit", "4.50", None)
    };

    let staff = db.get().await?.query_one("SELECT count(*) FILTER (WHERE rc.capability=$1), count(*) FILTER (WHERE rc.capability=$2) FROM roles r JOIN role_capabilities rc ON rc.role_id=r.id WHERE r.tenant_id=$3 AND r.code='staff'", &[&buying::APPROVE_ORDERS, &buying::RECORD_OPENING_ORDERS, &TENANT]).await?;
    check(
        staff.try_get::<_, i64>(0)? == 0 && staff.try_get::<_, i64>(1)? == 0,
        "Staff cannot approve orders or record opening orders",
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
        (
            order(" ", vec![steel("10")]),
            "Reference is required",
            "no reference",
        ),
        (order("OLD-PO-1", vec![]), "line", "no line"),
        (
            order(
                "OLD-PO-1",
                vec![
                    steel("1"),
                    NewOrderLine {
                        external_item_ref: "A".repeat(101),
                        ..steel("2")
                    },
                ],
            ),
            "Line 2: Item reference can have at most 100 characters.",
            "a long item reference names the second line",
        ),
        (
            order("OLD-PO-1", vec![unpriced]),
            "Line 1: Unit price is required",
            "no unit price",
        ),
        (
            order("OLD-PO-1", vec![steel("1_0")]),
            "Line 1: Quantity is not valid",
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
            && recorded.lines[0].requested_on.as_deref() == Some("2024-02-05")
            && recorded.lines[0].confirmed_on.as_deref() == Some("2024-02-08")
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
    let browse = |search: &str| ListBrowse {
        search: search.into(),
        sort: "number".into(),
        descending: true,
        offset: 0,
        limit: 100,
    };
    let choices = p
        .receivable_orders(db, manager, &[COMPANY], &browse("Finished order"))
        .await?;
    let today = jiff::Timestamp::now().to_zoned(crate::zone()).date();
    let overdue = p
        .browse_orders(db, manager, &[COMPANY], None, Some(today), &browse(""))
        .await?;
    let found = p
        .browse_orders(db, manager, &[COMPANY], None, None, &browse("OLD-PO-1"))
        .await?;
    check(
        choices.rows.is_empty()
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
        matches!(&over_twice, receiving::Outcome::Refused(reason) if reason.text().contains("Accepted quantity")),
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
            && next_due_fact(&detail)
                .is_some_and(|slot| slot.contains("—") && !slot.contains("Unknown"))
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

/// The same item can have two separate promises. Only the outstanding
/// quantity on the particular line determines which promise to chase.
pub(super) async fn split_deliveries(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
) -> Result<()> {
    use buying::{DeliveryFilter, NewOrder, OrderChanges, ReceiptLine};
    use jiff::ToSpan;
    use serde_json::json;
    let p = services.get::<Purchasing>(buying::SERVICE)?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let supplier = p.list_suppliers(db, manager, COMPANY, true).await?[0].id;
    let today: jiff::civil::Date = db
        .get()
        .await?
        .query_one(
            "SELECT base_company_today($1,$2)::text",
            &[&TENANT, &COMPANY],
        )
        .await?
        .try_get::<_, String>(0)?
        .parse()?;
    let yesterday = today.checked_sub(1.day())?.to_string();
    let next = today.checked_add(7.days())?.to_string();
    let later = today.checked_add(12.days())?.to_string();
    let part = || NewOrderLine {
        external_item_ref: "CLIP".into(),
        already_billed_quantity: "1".into(),
        ..order_line("Retaining clip", "6", "box", "2.50", None)
    };
    let draft = NewOrder {
        supplier_id: Some(supplier),
        currency_code: "MYR".into(),
        reference: "Split promise".into(),
        expected_on: later.clone(),
        lines: vec![
            NewOrderLine {
                requested_on: Some(next.clone()),
                ..part()
            },
            NewOrderLine {
                requested_on: Some(today.to_string()),
                confirmed_on: Some(yesterday.clone()),
                ..part()
            },
        ],
        ..NewOrder::default()
    };
    let order = bought(p.create_order(db, manager, COMPANY, &draft).await?)?;
    let id = order.id;
    let edit = OrderChanges {
        lines: Some(vec![part(), part()]),
        ..OrderChanges::default()
    };
    let updated = bought(p.update_order(db, manager, COMPANY, id, &edit).await?)?;
    check(
        updated.lines[1].confirmed_on.as_ref() == Some(&yesterday)
            && updated.lines[0].requested_on.as_ref() == Some(&next),
        "omitted dates survive draft replacement",
    )?;
    bought(p.submit_order(db, manager, COMPANY, id).await?)?;
    let sent = bought(p.send_order(db, manager, COMPANY, id).await?)?;
    let old_id = sent.lines[1].id;
    let amendment = OrderAmendment {
        reason: "Supplier moved the first delivery".into(),
        lines: vec![
            NewOrderLine {
                confirmed_on: Some(later.clone()),
                ..part()
            },
            part(),
        ],
        ..OrderAmendment::default()
    };
    let amended = bought(p.amend_order(db, manager, COMPANY, id, &amendment).await?)?;
    let old = p
        .get_order_line(db, manager, COMPANY, old_id)
        .await?
        .ok_or("missing previous line")?;
    check(
        old.line.superseded_by_amendment_id.is_some()
            && old.line.confirmed_on.as_ref() == Some(&yesterday)
            && amended.status == OrderStatus::Sent
            && amended.approved_by_user_id == sent.approved_by_user_id,
        "a date amendment retains release and the previous generation",
    )?;
    let revised = OrderAmendment {
        lines: vec![
            NewOrderLine {
                confirmed_on: Some(String::new()),
                ..part()
            },
            part(),
        ],
        ..amendment
    };
    let order = bought(p.amend_order(db, manager, COMPANY, id, &revised).await?)?;
    check(
        order.lines[0].confirmed_on.is_none()
            && order.lines[0].requested_on.as_ref() == Some(&next),
        "clearing a confirmation reveals the preserved request",
    )?;
    let line_id = order.lines[1].id;
    // A newer undated order pushes the older late one beyond the first page.
    let unknown = bought(
        p.create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                reference: "Split unknown".into(),
                expected_on: String::new(),
                lines: vec![part()],
                ..draft
            },
        )
        .await?,
    )?;
    let unknown_detail = page(
        db,
        services,
        manager,
        "order",
        HashMap::from([("id".into(), unknown.id.to_string())]),
    )
    .await?;
    let late_detail = page(
        db,
        services,
        manager,
        "order",
        HashMap::from([("id".into(), id.to_string())]),
    )
    .await?;
    check(
        next_due_fact(&unknown_detail)
            .is_some_and(|slot| slot.contains("Unknown") && !slot.contains("—"))
            && next_due_fact(&late_detail)
                .is_some_and(|slot| slot.contains(">Overdue<") && !slot.contains("Unknown")),
        "detail page shows Unknown for undated outstanding lines and Overdue for late dated ones",
    )?;
    let mut browse = ListBrowse {
        search: "Split ".into(),
        sort: "number".into(),
        descending: true,
        offset: 0,
        limit: 1,
    };
    let page = p
        .order_deliveries(db, manager, &[COMPANY], None, DeliveryFilter::All, &browse)
        .await?;
    check(
        page.total == 2
            && page.rows[0].order.id == unknown.id
            && page.rows[0].missing_dates == 1
            && page.rows[0].next_due.is_none(),
        "unknown dates stay unknown",
    )?;
    browse.sort = "next_due".into();
    browse.descending = false;
    let page = p
        .order_deliveries(db, manager, &[COMPANY], None, DeliveryFilter::All, &browse)
        .await?;
    check(
        page.rows[0].order.id == id
            && page.rows[0].distinct_dates == 2
            && page.rows[0].overdue_lines == 1
            && page.rows[0].next_due.as_ref() == Some(&yesterday),
        "next due sorts before paging, ignoring superseded lines",
    )?;
    let before = records(db).await?;
    let late = async |db: &mut Db| -> Result<Value> {
        let result = registry
            .read(
                db,
                manager,
                "supply_chain.purchasing.order.list",
                &json!({"company_id":COMPANY,"search":"Split ","overdue":true,"limit":1}),
            )
            .await?;
        Ok(result["result"].clone())
    };
    let result = late(db).await?;
    check(
        result["total"] == 1
            && result["records"][0]["id"] == id
            && result["records"][0]["next_due"] == yesterday
            && result["records"][0]["overdue_lines"] == 1
            && result["records"][0]["lines"][1]["already_billed_quantity"]
                .as_str()
                .is_some_and(|n| n.parse() == Ok(Decimal::ONE))
            && before == records(db).await?,
        "the read finds the late order before paging without changing bills or publishing facts",
    )?;
    let cut = p
        .browse_orders(
            db,
            manager,
            &[COMPANY],
            None,
            Some(yesterday.parse()?),
            &browse,
        )
        .await?;
    check(cut.total == 0, "due on the cutoff day is on time")?;
    let receipt = |n: i32| ReceiptLine {
        line_id,
        quantity: Decimal::from(n),
    };
    let partial = bought(
        p.record_receipt(db, manager, COMPANY, id, &[receipt(2)], Decimal::ZERO)
            .await?,
    )?;
    check(
        partial.outstanding_lines()[0].0.id == line_id && late(db).await?["total"] == 1,
        "part receipt keeps the earliest promise",
    )?;
    bought(
        p.record_receipt(db, manager, COMPANY, id, &[receipt(4)], Decimal::ZERO)
            .await?,
    )?;
    let page = p
        .order_deliveries(db, manager, &[COMPANY], None, DeliveryFilter::All, &browse)
        .await?;
    check(
        late(db).await?["total"] == 0
            && page.rows[0].next_due.as_ref() == Some(&next)
            && page.rows[0].distinct_dates == 1,
        "fulfilment advances the date and removes the order from Overdue",
    )?;
    let reversed = bought(
        p.reverse_receipt(db, manager, COMPANY, id, &[receipt(4)], "Count corrected")
            .await?,
    )?;
    check(
        reversed.outstanding_lines()[0].0.id == line_id && late(db).await?["total"] == 1,
        "reversing the receipt restores only the correct line",
    )?;
    check_paste_dates(db, services, manager).await?;
    check_date_sort(db, services, manager, supplier).await?;
    println!("Split delivery: /supply-chain/purchase-orders/{id}");
    Ok(())
}

/// Sorting order lines by a date keeps the undated ones last, in line order,
/// whichever way the dates run.
async fn check_date_sort(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    supplier: i64,
) -> Result<()> {
    use buying::NewOrder;
    let p = services.get::<Purchasing>(buying::SERVICE)?;
    let pages = services
        .get::<PageService<Scope, bilibi_database::Error>>("supply_chain/purchasing.pages")?;
    let line = |name: &str, day: Option<&str>| NewOrderLine {
        requested_on: day.map(Into::into),
        confirmed_on: day.map(Into::into),
        ..order_line(name, "1", "box", "2.50", None)
    };
    let draft = NewOrder {
        supplier_id: Some(supplier),
        currency_code: "MYR".into(),
        reference: "Date sort".into(),
        lines: vec![
            line("Undated first", None),
            line("Later", Some("2030-02-01")),
            line("Undated second", None),
            line("Sooner", Some("2030-01-01")),
        ],
        ..NewOrder::default()
    };
    let id = bought(p.create_order(db, scope, COMPANY, &draft).await?)?.id;
    let path = HashMap::from([("id".into(), id.to_string())]);
    for column in ["requested_on", "confirmed_on"] {
        for (direction, dated) in [("asc", ["Sooner", "Later"]), ("desc", ["Later", "Sooner"])] {
            let query = HashMap::from([
                ("lines_sort".into(), column.into()),
                ("lines_dir".into(), direction.into()),
            ]);
            let html = pages
                .0
                .render(PageRequest {
                    operation: "order",
                    scope: Some(scope),
                    path: &path,
                    query: &query,
                    body: &[],
                    framed: false,
                    db,
                })
                .await?
                .html;
            let at: Vec<_> = dated
                .into_iter()
                .chain(["Undated first", "Undated second"])
                .map(|name| html.find(name))
                .collect();
            check(
                at.iter().all(Option::is_some) && at.is_sorted(),
                &format!("{column} {direction} keeps undated lines last"),
            )?;
        }
    }
    Ok(())
}

fn draft_lines_section(html: &str) -> Option<&str> {
    html.split_once("id=\"order-form-lines\"")
        .and_then(|(_, rest)| rest.split_once("id=\"add-order-line\""))
        .map(|(section, _)| section)
}

fn line_section(draft: &str, row: u32) -> Option<&str> {
    let start = format!("id=\"order-line-{row}\"");
    let next = format!("id=\"order-line-{}\"", row + 1);
    draft
        .split_once(&start)
        .map(|(_, rest)| rest.split_once(&next).map_or(rest, |(section, _)| section))
}

async fn send_live(
    db: &mut Db,
    live: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Result<LiveBody> {
    live.update(LiveRequest {
        db,
        scope,
        credential: "walkthrough",
        input,
    })
    .await
    .map_err(Into::into)
}

async fn check_paste_dates(db: &mut Db, services: &Services, manager: &Scope) -> Result<()> {
    use serde_json::json;
    let p = services.get::<Purchasing>(buying::SERVICE)?;
    let tax = p
        .list_tax_codes(db, manager, COMPANY, true)
        .await?
        .into_iter()
        .next()
        .ok_or("no active tax code")?;
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let mut live = pages
        .0
        .mount(PageRequest {
            db,
            operation: "orders",
            scope: Some(manager),
            path: &HashMap::new(),
            query: &HashMap::from([("company".into(), COMPANY.to_string())]),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or("orders page did not mount")?;
    send_live(db, live.as_mut(), manager, LiveInput::Refresh).await?;
    let open = json!({"type": "open_order"});
    send_live(db, live.as_mut(), manager, LiveInput::Event(&open)).await?;

    let bad_requested = format!(
        "Steel rod\tSR-1\t10\tkg\t5.00\t{}\t2026-12-15\t2026-12-18\n\
         Copper wire\tCW-2\t4\tm\t3.50\t\t15/12/2026\t2026-12-20",
        tax.code
    );
    let form = json!({
        "type": "order_form",
        "order[company_id]": COMPANY.to_string(),
        "order[lines][0][description]": "Existing line",
        "order[paste]": bad_requested,
    });
    send_live(db, live.as_mut(), manager, LiveInput::Event(&form)).await?;
    let paste = json!({"type": "paste_order_lines"});
    let refused = send_live(db, live.as_mut(), manager, LiveInput::Event(&paste)).await?;
    let normalized = refused
        .html
        .replace("&#x2f;", "/")
        .replace("&#x2F;", "/")
        .replace("&#47;", "/");
    let draft = draft_lines_section(&normalized).ok_or("no draft lines section")?;
    check(
        normalized.contains("Requested date")
            && normalized.contains("15/12/2026")
            && normalized.contains("pasted row 2")
            && normalized.contains(&bad_requested)
            && draft.contains("Existing line")
            && !draft.contains("Steel rod")
            && !draft.contains("Copper wire")
            && !draft.contains("order-line-1"),
        "paste refuses unreadable requested date, preserves paste text and leaves draft intact",
    )?;

    for bad in ["2026-02-30", "15-Dec-2026"] {
        let pasted = format!("Valves\tVL-9\t2\tpcs\t12.00\t\t2026-02-20\t{bad}");
        let form = json!({
            "type": "order_form",
            "order[company_id]": COMPANY.to_string(),
            "order[paste]": pasted,
        });
        send_live(db, live.as_mut(), manager, LiveInput::Event(&form)).await?;
        let refused = send_live(db, live.as_mut(), manager, LiveInput::Event(&paste)).await?;
        let draft = draft_lines_section(&refused.html).ok_or("no draft lines section")?;
        check(
            refused.html.contains("Confirmed date")
                && refused.html.contains(bad)
                && refused.html.contains("pasted row 1")
                && refused.html.contains(&pasted)
                && !draft.contains("Valves")
                && !draft.contains("order-line-1"),
            &format!("paste refuses invalid confirmed date {bad} and preserves paste text"),
        )?;
    }

    let good = format!(
        "Steel rod\tSR-1\t10\tkg\t5.00\t{}\t2026-12-15\t2026-12-18\n\
         Copper wire\tCW-2\t4\tm\t3.50\t\t\t2026-12-22\n\
         Aluminium bar\tAB-4\t8\tm\t6.00\t\t2026-12-24\t\n\
         Brass nut\tBN-3\t100\tpcs\t0.25",
        tax.code
    );
    let form = json!({
        "type": "order_form",
        "order[company_id]": COMPANY.to_string(),
        "order[paste]": good,
    });
    send_live(db, live.as_mut(), manager, LiveInput::Event(&form)).await?;
    let pasted = send_live(db, live.as_mut(), manager, LiveInput::Event(&paste)).await?;
    let draft = draft_lines_section(&pasted.html).ok_or("no draft lines section")?;
    let row1 = line_section(draft, 1).ok_or("missing pasted row 1")?;
    let row2 = line_section(draft, 2).ok_or("missing pasted row 2")?;
    let row3 = line_section(draft, 3).ok_or("missing pasted row 3")?;
    let row4 = line_section(draft, 4).ok_or("missing pasted row 4")?;
    let (row2_before_conf, row2_conf) = row2
        .split_once("order_lines_2_confirmed_on")
        .ok_or("missing row 2 confirmed_on input")?;
    let (row3_before_conf, row3_conf) = row3
        .split_once("order_lines_3_confirmed_on")
        .ok_or("missing row 3 confirmed_on input")?;
    check(
        !pasted.html.contains("not a valid date")
            && !pasted.html.contains(&good)
            && !draft.contains("order-line-0")
            && row1.contains("Steel rod")
            && row1.contains("2026-12-15")
            && row1.contains("2026-12-18")
            && row2.contains("Copper wire")
            && !row2_before_conf.contains("2026-12-")
            && row2_conf.contains("2026-12-22")
            && row3.contains("Aluminium bar")
            && row3_before_conf.contains("2026-12-24")
            && !row3_conf.contains("2026-12-")
            && row4.contains("Brass nut")
            && !row4.contains("2026-12-"),
        "paste accepts ISO dates and keeps blank or omitted dates optional",
    )?;
    Ok(())
}
