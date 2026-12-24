//! Opening receipts: goods received before the company started here count on
//! the order and reach Finance through the order event, while no Receiving
//! event is recorded, so no subscriber moves stock. A loader calls the facade;
//! no reviewed operation records one.
use crate::{agent::Browser, order_line, COMPANY, TENANT};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{self as buying, NewOrder, Order, OrderStatus, Purchasing};
use bilibi_supply_chain_receiving::{
    self as receiving, NewLandedCost, NewLandedCostCharge, NewOpeningReceipt, NewReceipt,
    NewReceiptLine, Outcome, PostingQuery, Receipt, ReceiptKind, ReceiptQuery, ReceiptStatus,
    Receiving, Refusal,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const REVERSE: &str = "supply_chain.receiving.receipt.reverse";

fn check(holds: bool, label: &str) -> Result<()> {
    if !holds {
        return Err(format!("opening receipt proof: {label}").into());
    }
    println!("Opening receipt OK: {label}");
    Ok(())
}
fn bought<T>(outcome: buying::Outcome<T>) -> Result<T> {
    match outcome {
        buying::Outcome::Saved(value) => Ok(value),
        buying::Outcome::Refused(reason) => Err(reason.text().into()),
        buying::Outcome::CompanyArchived => Err("company archived".into()),
    }
}
fn kept<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        Outcome::Refused(reason) => Err(reason.text().into()),
        Outcome::CompanyArchived => Err("company archived".into()),
    }
}
fn refused<T>(outcome: Outcome<T>, text: &str, label: &str) -> Result<()> {
    match outcome {
        Outcome::Refused(reason) => {
            println!("Opening receipt refused: {label}: {}", reason.text());
            check(reason.text().contains(text), label)
        }
        _ => check(false, label),
    }
}

/// Everything a refused or repeated write must leave alone.
async fn records(db: &Db) -> Result<Value> {
    Ok(db.get().await?.query_one("SELECT jsonb_build_array((SELECT count(*) FROM supply_chain_receiving_receipts),(SELECT count(*) FROM supply_chain_receiving_receipt_lines),(SELECT count(*) FROM supply_chain_receiving_receipt_events),(SELECT sum(received_quantity) FROM supply_chain_purchasing_order_lines),(SELECT count(*) FROM base_events))", &[]).await?.try_get(0)?)
}
/// Every event Receiving published; Inventory moves stock on nothing else.
async fn stock_events(db: &Db) -> Result<i64> {
    Ok(db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE publisher='supply_chain/receiving'",
            &[],
        )
        .await?
        .try_get(0)?)
}
/// Exact quantities in the latest order snapshot consumed by Payables.
async fn finance_quantities(db: &Db, order: &Order) -> Result<(Decimal, Decimal)> {
    let row = db
        .get()
        .await?
        .query_one(
            "SELECT payload->'lines'->0->>'received_quantity', payload->'lines'->0->>'already_billed_quantity' \
             FROM base_events WHERE tenant_id=$1 AND name='supply_chain/purchasing.order_status_changed' \
             AND subject=$2 AND payload->'lines'->0->>'id'=$3 ORDER BY id DESC LIMIT 1",
            &[&TENANT, &format!("order:{}", order.id), &order.lines[0].id.to_string()],
        )
        .await?;
    Ok((
        row.try_get::<_, &str>(0)?.parse()?,
        row.try_get::<_, &str>(1)?.parse()?,
    ))
}

async fn page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
    path: HashMap<String, String>,
) -> Result<String> {
    let pages = services
        .get::<PageService<Scope, bilibi_database::Error>>("supply_chain/receiving.pages")?;
    Ok(pages
        .0
        .render(PageRequest {
            operation,
            scope: Some(scope),
            path: &path,
            query: &HashMap::new(),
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
    let plans = services.get::<Plans>("base/agent_api.plans")?;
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
    let browser = Browser {
        sessions: &sessions,
        token: &login.token,
    };
    let manager = sessions.check(&**db.get().await?, &login.token).await?;
    let manager = &manager;
    kept(r.configure(db, manager, COMPANY, "0").await?)?;

    let supplier = p
        .list_suppliers(db, manager, COMPANY, true)
        .await?
        .first()
        .map(|s| s.id)
        .ok_or("no active supplier")?;
    let mut input = NewOrder {
        supplier_id: Some(supplier),
        currency_code: "MYR".into(),
        reference: "Part-billed order".into(),
        lines: vec![order_line("Opening item", "10", "unit", "4.50", None)],
        ..NewOrder::default()
    };
    for invalid in ["-1", "0.00001", "10000000000000000"] {
        input.lines[0].already_billed_quantity = invalid.into();
        check(
            matches!(p.create_order(db, manager, COMPANY, &input).await?,
                buying::Outcome::Refused(buying::Refusal::Invalid(errors))
                if errors.iter().any(|e| e.line == Some(1) && e.field == "already_billed_quantity")),
            "invalid billing history cannot inflate or round the quantity left to bill",
        )?;
    }
    input.lines[0].already_billed_quantity = "3.1251".into();
    let billed: Decimal = "3.1251".parse()?;
    let order = bought(p.create_order(db, manager, COMPANY, &input).await?)?;
    let currency = |code: &str| buying::OrderChanges {
        currency_code: Some(code.into()),
        ..buying::OrderChanges::default()
    };
    check(
        matches!(p.update_order(db, manager, COMPANY, order.id, &currency("USD")).await?,
            buying::Outcome::Refused(buying::Refusal::Invalid(errors))
            if errors.len() == 1 && errors[0].field == "currency_code"),
        "a billed draft keeps the currency the supplier billed in",
    )?;
    let order = bought(
        p.update_order(db, manager, COMPANY, order.id, &currency("MYR"))
            .await?,
    )?;
    check(
        order.currency_code == "MYR" && order.lines[0].already_billed_quantity == billed,
        "a billed draft accepts an update that names the same currency",
    )?;
    bought(p.submit_order(db, manager, COMPANY, order.id).await?)?;
    bought(p.approve_order(db, admin, COMPANY, order.id, "").await?)?;
    let order = bought(p.send_order(db, manager, COMPANY, order.id).await?)?;
    let opening = |reference: &str, received_on: &str, quantity: &str| NewOpeningReceipt {
        reference: reference.into(),
        receipt: NewReceipt {
            order_id: order.id,
            received_on: Some(received_on.into()),
            supplier_reference: "DN-77".into(),
            lines: vec![NewReceiptLine {
                order_line_id: order.lines[0].id,
                received_quantity: quantity.into(),
                ..NewReceiptLine::default()
            }],
            ..NewReceipt::default()
        },
    };
    let stock = stock_events(db).await?;

    // Without the grant, every other receiving capability is not enough.
    let staff = db.get().await?.query_one("SELECT count(*) FILTER (WHERE rc.capability=$1), count(*) FILTER (WHERE rc.capability=$2) FROM roles r JOIN role_capabilities rc ON rc.role_id=r.id WHERE r.tenant_id=$3 AND r.code='staff'", &[&receiving::POST_RECEIPTS, &receiving::RECORD_OPENING, &TENANT]).await?;
    check(
        staff.try_get::<_, i64>(0)? == 1 && staff.try_get::<_, i64>(1)? == 0,
        "the Staff role posts receipts and cannot record opening receipts",
    )?;
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            receiving::RECORD_OPENING,
            Some(Direct::Deny),
        )
        .await?;
    let before = records(db).await?;
    let facade = r
        .record_opening_receipt(db, manager, COMPANY, &opening("OLD-1", "2024-03-15", "4"))
        .await;
    check(
        matches!(facade, Err(bilibi_database::Error::Forbidden)) && records(db).await? == before,
        "a user without the capability is refused and nothing is written",
    )?;
    grants
        .set_direct(db, admin, manager.user(), receiving::RECORD_OPENING, None)
        .await?;

    for (input, text, label) in [
        (
            opening("OLD-1", "2024-03-15", "10.0001"),
            "left to receive",
            "over the ordered quantity",
        ),
        (
            opening("OLD-1", "2999-01-01", "4"),
            "future",
            "a date in the future",
        ),
        (
            opening("OLD-1", "", "4"),
            "Received on can't be blank",
            "no received date",
        ),
        (
            opening(" ", "2024-03-15", "4"),
            "Reference can't be blank",
            "no reference",
        ),
    ] {
        refused(
            r.record_opening_receipt(db, manager, COMPANY, &input)
                .await?,
            text,
            label,
        )?;
    }
    check(
        records(db).await? == before,
        "refused opening receipts write nothing",
    )?;

    let saved = kept(
        r.record_opening_receipt(db, manager, COMPANY, &opening("OLD-1", "2024-03-15", "4"))
            .await?,
    )?;
    let id = saved.receipt.id;
    let receipt = r
        .get_receipt(db, manager, COMPANY, id)
        .await?
        .ok_or("opening receipt missing")?;
    check(
        !saved.already_recorded
            && receipt.opening
            && receipt.kind == ReceiptKind::Receipt
            && receipt.status == ReceiptStatus::Posted
            && receipt.received_on == "2024-03-15"
            && receipt.opening_reference.as_deref() == Some("OLD-1")
            && receipt.events.len() == 2,
        "one call records and posts the receipt with the past date and history",
    )?;
    let current = p
        .get_order(db, manager, COMPANY, order.id)
        .await?
        .ok_or("order missing")?;
    let lines = r.order_receipts(db, manager, COMPANY, order.id).await?;
    check(
        current.status == OrderStatus::PartiallyReceived
            && current.lines[0].received_quantity == Decimal::from(4)
            && lines[0].received_quantity == Decimal::from(4)
            && lines[0].receipts[0].opening,
        "the order counts the goods as received",
    )?;
    check(
        current.lines[0].already_billed_quantity == billed
            && finance_quantities(db, &order).await? == (Decimal::from(4), billed),
        "the order and its event show 4 received and 3.1251 already billed, leaving 0.8749",
    )?;
    let order_page = services
        .get::<PageService<Scope, bilibi_database::Error>>("supply_chain/purchasing.pages")?
        .0
        .render(PageRequest {
            operation: "order",
            scope: Some(manager),
            path: &HashMap::from([("id".into(), order.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
            db,
        })
        .await?
        .html;
    check(
        order_page.contains("3.1251 already billed"),
        "the order page shows the already billed quantity of the line",
    )?;
    let postings: Vec<Receipt> = {
        let mut after = None;
        let mut all = Vec::new();
        loop {
            let rows = r
                .list_postings(
                    db,
                    manager,
                    COMPANY,
                    PostingQuery {
                        after_posting_id: after,
                        limit: 500,
                    },
                )
                .await?;
            let Some(last) = rows.last() else { break all };
            after = Some(last.posting_id);
            all.extend(rows.into_iter().map(|row| row.receipt));
        }
    };
    check(
        stock_events(db).await? == stock && postings.iter().all(|posted| !posted.opening),
        "no Receiving event or posting feed row exists, so no stock moves",
    )?;

    // A rerun answers with the first receipt; other details are refused.
    let before = records(db).await?;
    let again = kept(
        r.record_opening_receipt(db, manager, COMPANY, &opening("OLD-1", "2024-03-15", "4.0"))
            .await?,
    )?;
    check(
        again.receipt.id == id && again.already_recorded && records(db).await? == before,
        "a rerun returns the same receipt and writes nothing",
    )?;
    refused(
        r.record_opening_receipt(db, manager, COMPANY, &opening("OLD-1", "2024-03-15", "5"))
            .await?,
        "different details",
        "the same reference with another quantity",
    )?;
    let mut bad_weight = opening("OLD-1", "2024-03-15", "4");
    bad_weight.receipt.lines[0].unit_weight = "5 kg".into();
    refused(
        r.record_opening_receipt(db, manager, COMPANY, &bad_weight)
            .await?,
        "different details",
        "the same reference with an invalid unit weight",
    )?;
    let rest = kept(
        r.record_opening_receipt(db, manager, COMPANY, &opening("OLD-2", "2024-04-02", "6"))
            .await?,
    )?;
    let closed = p
        .get_order(db, manager, COMPANY, order.id)
        .await?
        .ok_or("order missing")?;
    let rerun = kept(
        r.record_opening_receipt(db, manager, COMPANY, &opening("OLD-2", "2024-04-02", "6"))
            .await?,
    )?;
    check(
        closed.status == OrderStatus::Closed
            && rerun.already_recorded
            && rerun.receipt.id == rest.receipt.id,
        "a rerun also answers after the receipt closed the order",
    )?;
    let landed = r
        .create_landed_cost(
            db,
            manager,
            COMPANY,
            &NewLandedCost {
                currency_code: "MYR".into(),
                receipt_ids: vec![id],
                charges: vec![NewLandedCostCharge {
                    description: "Freight".into(),
                    currency_code: "MYR".into(),
                    amount: "10".into(),
                    allocation_method: "value".into(),
                    ..NewLandedCostCharge::default()
                }],
                ..NewLandedCost::default()
            },
        )
        .await?;
    check(
        matches!(
            landed,
            Outcome::Refused(Refusal::OpeningReceiptLandedCost(_))
        ),
        "an opening receipt takes no landed cost",
    )?;

    // Labels: the list, the record page and its History.
    let listed = r
        .list_receipts(
            db,
            manager,
            COMPANY,
            ReceiptQuery {
                order_id: Some(order.id),
                ..ReceiptQuery::default()
            },
        )
        .await?;
    let list_page = page(db, services, manager, "receipts", HashMap::new()).await?;
    let record_page = page(
        db,
        services,
        manager,
        "receipt",
        HashMap::from([("id".into(), id.to_string())]),
    )
    .await?;
    let history = record_page
        .split_once("id=\"receipt-history\"")
        .ok_or("no History card")?
        .1;
    check(
        listed.len() == 2
            && listed
                .iter()
                .all(|row| row.kind_text() == "Opening receipt")
            && list_page.contains("Opening receipt")
            && record_page.contains("Counted in the opening balance")
            && history.contains("Opening receipt"),
        "the list, the record page and History say Opening receipt",
    )?;

    // Reversal takes the goods off the order and still tells nobody.
    let reversed = plans
        .commit(
            db,
            manager,
            &browser,
            &[PlannedOperation {
                key: REVERSE.into(),
                input: json!({"company_id": COMPANY, "receipt_id": id, "reason": "Wrong quantity"}),
            }],
        )
        .await?;
    let reversal = reversed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .ok_or("no reversal id")?;
    let reversal = r
        .get_receipt(db, manager, COMPANY, reversal)
        .await?
        .ok_or("reversal missing")?;
    let reopened = p
        .get_order(db, manager, COMPANY, order.id)
        .await?
        .ok_or("order missing")?;
    check(
        reversal.opening
            && reversal.kind_text() == "Opening receipt reversal"
            && reopened.status == OrderStatus::PartiallyReceived
            && reopened.lines[0].received_quantity == Decimal::from(6)
            && finance_quantities(db, &order).await? == (Decimal::from(6), billed)
            && stock_events(db).await? == stock,
        "a reversal takes the goods off the order and records no Receiving event",
    )?;
    let before = records(db).await?;
    let after_reversal = kept(
        r.record_opening_receipt(db, manager, COMPANY, &opening("OLD-1", "2024-03-15", "4"))
            .await?,
    )?;
    check(
        after_reversal.already_recorded
            && after_reversal.receipt.reversed_by_receipt_id == Some(reversal.id)
            && records(db).await? == before,
        "a rerun after a reversal does not record the goods again",
    )?;

    // A normal receipt on the same order still announces the goods.
    let normal = kept(
        r.create_receipt(
            db,
            manager,
            COMPANY,
            &opening("", "2026-01-05", "1").receipt,
        )
        .await?,
    )?;
    let normal = kept(r.post_receipt(db, manager, COMPANY, normal.id).await?)?;
    check(
        !normal.opening
            && stock_events(db).await? == stock + 1
            && finance_quantities(db, &order).await? == (Decimal::from(7), billed),
        "a normal receipt increases received quantity and keeps the prior billing unchanged",
    )?;
    let client = bilibi_walkthrough_fixture::checking().await?;
    check(
        client
            .execute(
                "UPDATE supply_chain_receiving_receipts SET opening=false,opening_reference=NULL WHERE id=$1",
                &[&id],
            )
            .await
            .is_err(),
        "PostgreSQL keeps the opening mark and reference",
    )?;
    println!(
        "Opening receipts: open /supply-chain/receipts/{id} and /supply-chain/purchase-orders/{} as manager@example.test.",
        order.id
    );
    Ok(())
}
