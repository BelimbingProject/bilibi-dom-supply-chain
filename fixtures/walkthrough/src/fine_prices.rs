//! Unit prices finer than the currency's minor unit: a four-decimal price goes
//! through a price agreement, a request, an order made and amended by the agent
//! operations, the order event Finance copies, a posted receipt and a return,
//! and each one keeps it exactly. A fifth decimal is refused, never rounded.
use crate::{agent::Browser, decimal, supplier, COMPANY};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    NewGoodsReturn, NewRequest, NewRequestLine, OrderQuery, Outcome, Purchasing, ReturnLineInput,
    SERVICE,
};
use bilibi_supply_chain_receiving::{
    NewReceipt, NewReceiptLine, Outcome as ReceiptOutcome, Receiving, SERVICE as RECEIVING,
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const PRICE: &str = "0.0125";
const ITEM: &str = "WASHER-M3";

fn same(actual: &str, expected: &str, label: &str) -> Result<()> {
    println!("four-decimal price: {label}: {actual}");
    if decimal(actual) == decimal(expected) {
        Ok(())
    } else {
        Err(format!("{label}: expected {expected}, got {actual}").into())
    }
}

pub(super) fn saved<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(record) => Ok(record),
        Outcome::Refused(refusal) => Err(refusal.text().into()),
        Outcome::CompanyArchived => Err("company archived".into()),
    }
}

pub(super) fn received<T>(outcome: ReceiptOutcome<T>) -> Result<T> {
    match outcome {
        ReceiptOutcome::Saved(record) => Ok(record),
        ReceiptOutcome::Refused(refusal) => Err(refusal.text().into()),
        ReceiptOutcome::CompanyArchived => Err("company archived".into()),
    }
}

/// Previews one operation, then commits it: the preview and the saved record.
pub(super) async fn plan(
    db: &mut Db,
    plans: &Plans,
    manager: &Scope,
    browser: &Browser<'_>,
    key: &str,
    input: Value,
) -> Result<(Value, Value)> {
    let operation = [PlannedOperation {
        key: key.into(),
        input,
    }];
    let review = plans.preview(db, browser, &operation).await?;
    if review["valid"] != true {
        return Err(format!("{key} did not preview: {review}").into());
    }
    let done = plans.commit(db, manager, browser, &operation).await?;
    Ok((
        review["results"][0]["preview"]["result"].clone(),
        done["results"][0]["result"]["result"].clone(),
    ))
}

pub(super) async fn run(db: &mut Db, services: &Services, admin: &Scope) -> Result<()> {
    let purchasing = &*services.get::<Purchasing>(SERVICE)?;
    let receiving = &*services.get::<Receiving>(RECEIVING)?;
    let plans = &*services.get::<Plans>("base/agent_api.plans")?;
    let sessions = &*services.get::<Sessions>("base/session.sessions")?;
    let login = services
        .get::<bilibi_user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let browser = Browser {
        sessions,
        token: &login.token,
    };
    let manager = &sessions.check(&**db.get().await?, &login.token).await?;
    let vendor = saved(
        purchasing
            .create_supplier(db, manager, COMPANY, &supplier("FASTENER", "Fastener Co."))
            .await?,
    )?;

    let agreement = json!({
        "company_id": COMPANY, "supplier_id": vendor.id, "external_item_ref": ITEM,
        "currency_code": "MYR", "min_quantity": "0", "unit_price": PRICE,
        "effective_on": "2026-01-01",
    });
    let key = "supply_chain.purchasing.price_agreement.save";
    let mut finer = agreement.clone();
    finer["unit_price"] = json!("0.01255");
    match plan(db, plans, manager, &browser, key, finer).await {
        Err(error) => println!("four-decimal price: a fifth decimal is refused: {error}"),
        Ok(_) => return Err("a five-decimal price was saved".into()),
    }
    plan(db, plans, manager, &browser, key, agreement).await?;
    let agreements = purchasing
        .list_price_agreements(db, manager, COMPANY, Some(vendor.id), 0)
        .await?;
    same(&agreements[0].unit_price.to_string(), PRICE, "agreement")?;

    let request = saved(
        purchasing
            .create_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    title: "Washers".into(),
                    currency_code: "MYR".into(),
                    lines: vec![NewRequestLine {
                        description: "Washer M3".into(),
                        external_item_ref: ITEM.into(),
                        quantity: "1000".into(),
                        unit: "pcs".into(),
                        estimated_unit_price: PRICE.into(),
                    }],
                    ..NewRequest::default()
                },
            )
            .await?,
    )?;
    let estimate = request.lines[0].estimated_unit_price.unwrap_or_default();
    same(&estimate.to_string(), PRICE, "request estimate")?;

    // The first line takes the agreement's price, the second one is typed.
    let lines = |washers: &str| {
        json!([
            {"description": "Washer M3", "external_item_ref": ITEM, "quantity": "1000", "unit": "pcs", "unit_price": washers},
            {"description": "Shim", "quantity": "3", "unit": "pcs", "unit_price": "1.2345"},
        ])
    };
    let (review, _) = plan(
        db,
        plans,
        manager,
        &browser,
        "supply_chain.purchasing.order.create",
        json!({
            "company_id": COMPANY, "supplier_id": vendor.id, "currency_code": "MYR",
            "reference": "Four-decimal prices", "lines": lines(""),
        }),
    )
    .await?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    same(&text(&review["lines"][0]["unit_price"]), PRICE, "preview")?;
    let order = purchasing
        .list_orders(
            db,
            manager,
            COMPANY,
            OrderQuery {
                supplier_id: Some(vendor.id),
                ..OrderQuery::default()
            },
        )
        .await?
        .remove(0);
    let id = order.id;
    same(&order.lines[0].unit_price.to_string(), PRICE, "order line")?;
    same(
        &order.lines[0].line_total.to_string(),
        "12.50",
        "line total",
    )?;
    same(&order.lines[1].unit_price.to_string(), "1.2345", "typed")?;
    // 3.7035, rounded to the currency's decimals.
    same(
        &order.lines[1].line_total.to_string(),
        "3.70",
        "typed total",
    )?;

    saved(purchasing.submit_order(db, manager, COMPANY, id).await?)?;
    saved(purchasing.approve_order(db, admin, COMPANY, id, "").await?)?;
    plan(
        db,
        plans,
        manager,
        &browser,
        "supply_chain.purchasing.order.amend",
        json!({
            "company_id": COMPANY, "order_id": id, "expected_amendment_count": 0,
            "reason": "Confirm the prices", "lines": lines(PRICE),
        }),
    )
    .await?;
    let order = purchasing
        .get_order(db, manager, COMPANY, id)
        .await?
        .ok_or("the amended order is missing")?;
    same(&order.lines[0].unit_price.to_string(), PRICE, "amended")?;
    let event: String = db
        .get()
        .await?
        .query_one(
            "SELECT payload #>> '{lines,0,unit_price}' FROM base_events \
             WHERE publisher='supply_chain/purchasing' AND name='supply_chain/purchasing.order_amended' \
               AND subject=$1 AND payload #>> '{lines,0,id}'=$2",
            &[&format!("order:{id}"), &order.lines[0].id.to_string()],
        )
        .await?
        .get(0);
    same(&event, PRICE, "order event")?;

    saved(purchasing.send_order(db, manager, COMPANY, id).await?)?;
    let line_id = order.lines[0].id;
    let receipt = received(
        receiving
            .create_receipt(
                db,
                manager,
                COMPANY,
                &NewReceipt {
                    order_id: id,
                    lines: vec![NewReceiptLine {
                        order_line_id: line_id,
                        received_quantity: "400".into(),
                        ..NewReceiptLine::default()
                    }],
                    ..NewReceipt::default()
                },
            )
            .await?,
    )?;
    let receipt = received(
        receiving
            .post_receipt(db, manager, COMPANY, receipt.id)
            .await?,
    )?;
    same(&receipt.lines[0].unit_price.to_string(), PRICE, "receipt")?;

    let goods = saved(
        purchasing
            .create_return(
                db,
                manager,
                COMPANY,
                &NewGoodsReturn {
                    order_id: Some(id),
                    reason: "Wrong finish".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: line_id,
                        quantity: "100".into(),
                    }],
                },
            )
            .await?,
    )?;
    same(&goods.lines[0].unit_price.to_string(), PRICE, "return")?;
    println!(
        "four-decimal price: open /supply-chain/price-agreements, /supply-chain/purchase-requests/{}, /supply-chain/purchase-orders/{id} and return {} on /supply-chain/purchase-returns; each shows {PRICE}.",
        request.id, goods.return_number
    );
    Ok(())
}
