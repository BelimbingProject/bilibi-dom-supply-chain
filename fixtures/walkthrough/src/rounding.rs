//! Money follows its currency: every line is quantity times unit price rounded
//! half away from zero to the currency's decimals, tax is worked out from the
//! rounded line, and totals add rounded lines. The order, its preview, the
//! order-line port, a request's approval amount and a landed cost all agree.
use crate::{
    agent::Browser,
    decimal,
    fine_prices::{plan, received, saved},
    supplier, tax_code, COMPANY,
};
use bilibi_agent_api::plans::Plans;
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_ports::Ports;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderCharge, NewOrderLine, NewRequest, NewRequestLine, Order, Outcome, Purchasing,
    SERVICE,
};
use bilibi_supply_chain_receiving::{
    NewLandedCost, NewLandedCostCharge, NewReceipt, NewReceiptLine, Outcome as ReceiptOutcome,
    Receiving, SERVICE as RECEIVING,
};
use bilibi_tenancy::Scope;
use bilibi_workflow::Engine;
use rust_decimal::Decimal;
use serde_json::{json, Value};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Compares the text, so a missing or extra decimal is a failure too.
fn exact(actual: impl ToString, expected: &str, label: &str) -> Result<()> {
    let actual = actual.to_string();
    println!("rounded money: {label}: {actual}");
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: expected {expected}, got {actual}").into())
    }
}

fn line(quantity: &str, unit_price: &str, tax_code_id: Option<i64>) -> NewOrderLine {
    NewOrderLine {
        description: format!("{quantity} at {unit_price}"),
        quantity: quantity.into(),
        unit: "pcs".into(),
        unit_price: unit_price.into(),
        tax_code_id,
        ..NewOrderLine::default()
    }
}

fn totals(order: &Order, expected: [&str; 3], label: &str) -> Result<()> {
    exact(order.subtotal, expected[0], &format!("{label} subtotal"))?;
    exact(order.tax_total, expected[1], &format!("{label} tax"))?;
    exact(order.total, expected[2], &format!("{label} total"))
}

pub(super) async fn run(db: &mut Db, services: &Services, admin: &Scope) -> Result<()> {
    let purchasing = &*services.get::<Purchasing>(SERVICE)?;
    let receiving = &*services.get::<Receiving>(RECEIVING)?;
    let plans = &*services.get::<Plans>("base/agent_api.plans")?;
    let sessions = &*services.get::<Sessions>("base/session.sessions")?;
    let ports = &*services.get::<Ports>(bilibi_ports::SERVICE)?;
    let workflow = &*services.get::<Engine>(bilibi_workflow::SERVICE)?;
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
            .create_supplier(db, manager, COMPANY, &supplier("ROUND-CO", "Rounding Co."))
            .await?,
    )?;
    let tax = saved(
        purchasing
            .create_tax_code(db, manager, COMPANY, &tax_code("SVC-6", "Service 6%", "6"))
            .await?,
    )?;
    let order = |currency: &str, lines: Vec<NewOrderLine>| NewOrder {
        supplier_id: Some(vendor.id),
        currency_code: currency.into(),
        lines,
        ..NewOrder::default()
    };

    // 0.495 is 0.50 on each line, so three of them are 1.50 and not 1.49; the
    // tax on 1.00 is 0.06, where the tax on 1.0048 would be 0.0603.
    let myr = saved(
        purchasing
            .create_order(
                db,
                manager,
                COMPANY,
                &order(
                    "MYR",
                    vec![
                        line("1.5", "0.33", None),
                        line("1.5", "0.33", None),
                        line("1.5", "0.33", None),
                        line("1", "1.0048", Some(tax.id)),
                        line("1000", "0.0125", None),
                    ],
                ),
            )
            .await?,
    )?;
    exact(myr.lines[0].line_total, "0.50", "1.5 x 0.33")?;
    exact(myr.lines[3].tax_amount, "0.06", "6% of 1 x 1.0048")?;
    exact(myr.lines[4].line_total, "12.50", "1000 x 0.0125")?;
    totals(&myr, ["15.00", "0.06", "15.06"], "MYR")?;

    let port: Value = ports
        .call(
            &**db.get().await?,
            manager,
            "supply_chain/purchasing.order_line",
            &json!({"company_id": COMPANY, "line_id": myr.lines[0].id}),
        )
        .await?;
    exact(
        port["line_total"].as_str().unwrap_or("none"),
        "0.50",
        "order-line port",
    )?;

    // A yen has no smaller unit, a dinar has three decimals.
    let ten = saved(
        purchasing
            .create_tax_code(
                db,
                manager,
                COMPANY,
                &tax_code("SVC-10", "Service 10%", "10"),
            )
            .await?,
    )?;
    for (currency, quantity, price, expected) in [
        ("JPY", "3", "33.5", ["101", "10", "111"]),
        ("KWD", "1.5", "0.333", ["0.500", "0.050", "0.550"]),
    ] {
        let input = order(currency, vec![line(quantity, price, Some(ten.id))]);
        let made = saved(
            purchasing
                .create_order(db, manager, COMPANY, &input)
                .await?,
        )?;
        totals(&made, expected, currency)?;
    }

    // The preview a person approves shows the totals the saved order has.
    let amend = json!({
        "company_id": COMPANY, "order_id": myr.id, "expected_amendment_count": 0,
        "reason": "One line less",
        "lines": [
            {"description": "Half", "quantity": "1.5", "unit": "pcs", "unit_price": "0.33"},
            {"description": "Half", "quantity": "1.5", "unit": "pcs", "unit_price": "0.33"},
        ],
    });
    saved(
        purchasing
            .submit_order(db, manager, COMPANY, myr.id)
            .await?,
    )?;
    saved(
        purchasing
            .approve_order(db, admin, COMPANY, myr.id, "")
            .await?,
    )?;
    let (review, _) = plan(
        db,
        plans,
        manager,
        &browser,
        "supply_chain.purchasing.order.amend",
        amend,
    )
    .await?;
    let shown = review.to_string();
    if !shown.contains("\"1.00\"") || shown.contains("0.99") {
        return Err(format!("the amendment preview does not show 1.00: {shown}").into());
    }
    let amended = purchasing
        .get_order(db, manager, COMPANY, myr.id)
        .await?
        .ok_or("the amended order is missing")?;
    totals(&amended, ["1.00", "0.00", "1.00"], "amended")?;

    // An amount that cannot be paid is refused, not rounded.
    for (currency, amount) in [("MYR", "1.005"), ("JPY", "10.5")] {
        let mut input = order("MYR", vec![line("1", "1", None)]);
        input.charges = vec![NewOrderCharge {
            description: "Freight".into(),
            charge_type: "freight".into(),
            supplier_id: None,
            currency_code: currency.into(),
            amount: amount.into(),
            allocation_method: "value".into(),
        }];
        match purchasing
            .create_order(db, manager, COMPANY, &input)
            .await?
        {
            Outcome::Refused(refusal) => println!(
                "rounded money: a {currency} {amount} charge is refused: {}",
                refusal.text()
            ),
            _ => return Err(format!("a {currency} {amount} charge was saved").into()),
        }
    }

    // 3 x 333.3320 is 999.996: the page says 1000.00, so the rule that starts
    // at 1000 applies to it and the approval records the same amount.
    let request = saved(
        purchasing
            .create_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    title: "Just at the threshold".into(),
                    currency_code: "USD".into(),
                    category: "operations".into(),
                    lines: vec![NewRequestLine {
                        description: "Gauge".into(),
                        quantity: "3".into(),
                        unit: "pcs".into(),
                        estimated_unit_price: "333.3320".into(),
                        ..NewRequestLine::default()
                    }],
                    ..NewRequest::default()
                },
            )
            .await?,
    )?;
    exact(request.estimated_total(), "1000.00", "request estimate")?;
    let request = saved(
        purchasing
            .submit_request(db, manager, COMPANY, request.id)
            .await?,
    )?;
    let round = request
        .approval_request_id
        .ok_or("the request opened no approval round")?;
    let detail = workflow.approval_detail(db, admin, round).await?;
    exact(
        detail.request.stages.len(),
        "2",
        "approval stages from 1000",
    )?;

    // Landed cost by value: 3 x 0.335 is EUR 1.01 before it is converted.
    let mut euro = order("EUR", vec![line("3", "0.335", None), line("1", "1", None)]);
    euro.reference = "Rounded value basis".into();
    let euro = saved(purchasing.create_order(db, manager, COMPANY, &euro).await?)?;
    saved(
        purchasing
            .submit_order(db, manager, COMPANY, euro.id)
            .await?,
    )?;
    saved(
        purchasing
            .approve_order(db, admin, COMPANY, euro.id, "")
            .await?,
    )?;
    saved(purchasing.send_order(db, manager, COMPANY, euro.id).await?)?;
    let receipt = received(
        receiving
            .create_receipt(
                db,
                manager,
                COMPANY,
                &NewReceipt {
                    order_id: euro.id,
                    received_on: Some("2026-11-01".into()),
                    lines: euro
                        .lines
                        .iter()
                        .map(|line| NewReceiptLine {
                            order_line_id: line.id,
                            received_quantity: line.quantity.to_string(),
                            ..NewReceiptLine::default()
                        })
                        .collect(),
                    ..NewReceipt::default()
                },
            )
            .await?,
    )?;
    received(
        receiving
            .post_receipt(db, manager, COMPANY, receipt.id)
            .await?,
    )?;
    let cost = |amount: &str| NewLandedCost {
        effective_on: Some("2026-11-01".into()),
        currency_code: "EUR".into(),
        receipt_ids: vec![receipt.id],
        charges: vec![NewLandedCostCharge {
            description: "Courier".into(),
            charge_type: "freight".into(),
            currency_code: "EUR".into(),
            amount: amount.into(),
            allocation_method: "value".into(),
            ..NewLandedCostCharge::default()
        }],
        ..NewLandedCost::default()
    };
    match receiving
        .create_landed_cost(db, manager, COMPANY, &cost("2.015"))
        .await?
    {
        ReceiptOutcome::Refused(refusal) => println!(
            "rounded money: a EUR 2.015 landed cost charge is refused: {}",
            refusal.text()
        ),
        _ => return Err("a EUR 2.015 landed cost charge was saved".into()),
    }
    let landed = received(
        receiving
            .create_landed_cost(db, manager, COMPANY, &cost("2.01"))
            .await?,
    )?;
    let landed = received(
        receiving
            .post_landed_cost(db, manager, COMPANY, landed.id)
            .await?,
    )?;
    let basis: Vec<Decimal> = landed
        .allocations
        .iter()
        .map(|allocation| allocation.basis_value.normalize())
        .collect();
    if basis != [decimal("1.01"), decimal("1")] {
        return Err(format!("landed cost basis: expected 1.01 and 1, got {basis:?}").into());
    }
    exact(
        landed.total_allocated().normalize(),
        "2.01",
        "landed cost allocated",
    )?;
    println!(
        "rounded money: open /supply-chain/purchase-orders/{} and /supply-chain/purchase-requests/{}.",
        myr.id, request.id
    );
    Ok(())
}
