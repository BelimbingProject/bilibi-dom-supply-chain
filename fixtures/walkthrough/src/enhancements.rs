//! Price agreements, purchase returns and custom fields, through the facades.
use bilibi_database::{Context, Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    NewGoodsReturn, NewOrder, NewOrderLine, NewPriceAgreement, NewRequest, NewRequestLine,
    OrderFromRequest, Outcome, Purchasing, ReceiptLine, Refusal, RequestSubmitGuard,
    ReturnLineInput, SubmitGuardFuture, MODULE, REQUEST_SUBMIT_GUARDS,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};

static GUARD_ACTIVE: AtomicBool = AtomicBool::new(false);

fn walkthrough_submit_guard<'a>(
    _client: bilibi_ports::PortClient<'a>,
    _scope: &'a Scope,
    _company_id: i64,
    request: &'a bilibi_supply_chain_purchasing::Request,
) -> SubmitGuardFuture<'a> {
    Box::pin(async move {
        if GUARD_ACTIVE.load(Ordering::Relaxed)
            && request
                .lines
                .iter()
                .any(|line| line.external_item_ref.as_deref() == Some("GUARD-BLOCK"))
        {
            return Ok(Err(format!(
                "Walkthrough guard refused request {} on item GUARD-BLOCK.",
                request.request_number
            )));
        }
        Ok(Ok(()))
    })
}

static WALKTHROUGH_GUARD: RequestSubmitGuard = RequestSubmitGuard {
    check: walkthrough_submit_guard,
};

bilibi_walkthrough_fixture::inventory::submit! {
    bilibi_module_registry::Contribution::new(
        REQUEST_SUBMIT_GUARDS,
        "supply_chain/purchasing.walkthrough_guard",
        bilibi_module_registry::Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &WALKTHROUGH_GUARD,
    )
}

const COMPANY: i64 = 1;

fn show<T: std::fmt::Debug>(step: &str, result: Result<Outcome<T>>) -> Option<T> {
    match result {
        Ok(Outcome::Saved(record)) => {
            println!("{step}: saved {record:?}");
            Some(record)
        }
        Ok(Outcome::Refused(refusal)) => {
            println!("{step}: refused ({})", refusal.text());
            None
        }
        Ok(Outcome::CompanyArchived) => {
            println!("{step}: refused (company archived)");
            None
        }
        Err(error) => {
            println!("{step}: {error}");
            None
        }
    }
}

fn saved<T>(record: Option<T>) -> Result<T> {
    record.ok_or(Error::Internal)
}

pub async fn run(
    db: &mut Db,
    services: &Services,
    purchasing: &Purchasing,
    manager: &Scope,
) -> Result<()> {
    let supplier = purchasing
        .list_suppliers(db, manager, COMPANY, true)
        .await?
        .into_iter()
        .find(|supplier| supplier.code == "KEDAI-BESI")
        .ok_or(Error::Internal)?;
    let base = saved(show(
        "manager saves a price for MILL-NORTH from any quantity",
        purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &NewPriceAgreement {
                    supplier_id: Some(supplier.id),
                    external_item_ref: "MILL-NORTH".into(),
                    currency_code: "MYR".into(),
                    min_quantity: "0".into(),
                    unit_price: "12.50".into(),
                    effective_on: "2026-01-01".into(),
                    active: true,
                    ..NewPriceAgreement::default()
                },
            )
            .await,
    ))?;
    show(
        "manager overlaps that price",
        purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &NewPriceAgreement {
                    supplier_id: Some(supplier.id),
                    external_item_ref: "MILL-NORTH".into(),
                    currency_code: "MYR".into(),
                    min_quantity: "0".into(),
                    unit_price: "11".into(),
                    effective_on: "2026-06-01".into(),
                    active: true,
                    ..NewPriceAgreement::default()
                },
            )
            .await,
    );
    let bulk = saved(show(
        "manager saves a lower price from 100",
        purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &NewPriceAgreement {
                    supplier_id: Some(supplier.id),
                    external_item_ref: "MILL-NORTH".into(),
                    currency_code: "MYR".into(),
                    min_quantity: "100".into(),
                    unit_price: "10".into(),
                    effective_on: "2026-01-01".into(),
                    active: true,
                    ..NewPriceAgreement::default()
                },
            )
            .await,
    ))?;
    saved(show(
        "manager saves a price that ended in January",
        purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &NewPriceAgreement {
                    supplier_id: Some(supplier.id),
                    external_item_ref: "MILL-OLD".into(),
                    currency_code: "MYR".into(),
                    min_quantity: "0".into(),
                    unit_price: "4".into(),
                    effective_on: "2026-01-01".into(),
                    effective_until: "2026-01-31".into(),
                    active: true,
                    ..NewPriceAgreement::default()
                },
            )
            .await,
    ))?;
    let small = purchasing
        .quote_price(
            db,
            manager,
            COMPANY,
            supplier.id,
            "MYR",
            "MILL-NORTH",
            Decimal::new(10, 0),
            Some("2026-12-04"),
        )
        .await?
        .map_err(|_| Error::Internal)?;
    let large = purchasing
        .quote_price(
            db,
            manager,
            COMPANY,
            supplier.id,
            "MYR",
            "MILL-NORTH",
            Decimal::new(150, 0),
            Some("2026-12-04"),
        )
        .await?
        .map_err(|_| Error::Internal)?;
    let expired = purchasing
        .quote_price(
            db,
            manager,
            COMPANY,
            supplier.id,
            "MYR",
            "MILL-OLD",
            Decimal::new(1, 0),
            Some("2026-12-04"),
        )
        .await?
        .map_err(|_| Error::Internal)?;
    println!(
        "lookup 10 -> {:?} {}, lookup 150 -> {:?} {}, lookup after the end date -> {:?}",
        small.map(|quote| quote.price_agreement_id),
        small.map(|quote| quote.unit_price).unwrap_or_default(),
        large.map(|quote| quote.price_agreement_id),
        large.map(|quote| quote.unit_price).unwrap_or_default(),
        expired.map(|quote| quote.unit_price)
    );
    if small.map(|quote| quote.price_agreement_id) != Some(base.id)
        || large.map(|quote| quote.price_agreement_id) != Some(bulk.id)
        || expired.is_some()
    {
        return Err(Error::Internal);
    }
    let filled = saved(show(
        "manager drafts an order with a blank unit price",
        purchasing
            .create_order(
                db,
                manager,
                COMPANY,
                &NewOrder {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    lines: vec![NewOrderLine {
                        description: "Mill north bolt".into(),
                        external_item_ref: "MILL-NORTH".into(),
                        quantity: "10".into(),
                        unit: "pcs".into(),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await,
    ))?;
    let filled_line = filled.lines.first().ok_or(Error::Internal)?;
    println!(
        "blank price stored {} from agreement {:?}",
        filled_line.unit_price, filled_line.price_agreement_id
    );
    if filled_line.unit_price != Decimal::new(1250, 2)
        || filled_line.price_agreement_id != Some(base.id)
    {
        return Err(Error::Internal);
    }
    let typed = saved(show(
        "manager drafts an order with a typed price",
        purchasing
            .create_order(
                db,
                manager,
                COMPANY,
                &NewOrder {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    lines: vec![NewOrderLine {
                        description: "Mill north bolt".into(),
                        external_item_ref: "MILL-NORTH".into(),
                        quantity: "10".into(),
                        unit: "pcs".into(),
                        unit_price: "9".into(),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await,
    ))?;
    let typed_line = typed.lines.first().ok_or(Error::Internal)?;
    println!(
        "typed price stored {} from agreement {:?}",
        typed_line.unit_price, typed_line.price_agreement_id
    );
    if typed_line.unit_price != Decimal::new(9, 0) || typed_line.price_agreement_id.is_some() {
        return Err(Error::Internal);
    }

    saved(show(
        "manager confirms the priced order",
        purchasing
            .submit_order(db, manager, COMPANY, filled.id)
            .await,
    ))?;
    saved(show(
        "manager sends the priced order",
        purchasing.send_order(db, manager, COMPANY, filled.id).await,
    ))?;
    let received = saved(show(
        "manager receives 12 against 10 within tolerance",
        purchasing
            .record_receipt(
                db,
                manager,
                COMPANY,
                filled.id,
                &[ReceiptLine {
                    line_id: filled_line.id,
                    quantity: Decimal::new(12, 0),
                }],
                Decimal::new(20, 0),
            )
            .await,
    ))?;
    println!(
        "after full receipt the order is {}",
        received.status.as_str()
    );
    let corrected = saved(show(
        "reversing one excess unit keeps the order closed",
        purchasing
            .reverse_receipt(
                db,
                manager,
                COMPANY,
                filled.id,
                &[ReceiptLine {
                    line_id: filled_line.id,
                    quantity: Decimal::ONE,
                }],
                "Count corrected",
            )
            .await,
    ))?;
    let excess = saved(show(
        "draft a return of the last excess unit",
        purchasing
            .create_return(
                db,
                manager,
                COMPANY,
                &NewGoodsReturn {
                    order_id: Some(filled.id),
                    reason: "Extra unit".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: filled_line.id,
                        quantity: "1".into(),
                    }],
                },
            )
            .await,
    ))?;
    saved(show(
        "returning the last excess unit keeps the order closed",
        purchasing
            .submit_return(db, manager, COMPANY, excess.id)
            .await,
    ))?;
    let full = purchasing
        .get_order(db, manager, COMPANY, filled.id)
        .await?
        .ok_or(Error::Internal)?;
    for (order, count) in [(&corrected, 11), (&full, 10)] {
        if order.status.as_str() != "closed"
            || order.lines[0].received_quantity != Decimal::from(count)
            || order.events.len() != received.events.len()
            || order.closed_at != received.closed_at
        {
            return Err(Error::Internal);
        }
    }
    let goods = saved(show(
        "manager drafts a return of 4",
        purchasing
            .create_return(
                db,
                manager,
                COMPANY,
                &NewGoodsReturn {
                    order_id: Some(filled.id),
                    reason: "Damaged on arrival".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: filled_line.id,
                        quantity: "4".into(),
                    }],
                },
            )
            .await,
    ))?;
    let posted = saved(show(
        "manager posts the return directly",
        purchasing
            .submit_return(db, manager, COMPANY, goods.id)
            .await,
    ))?;
    let reopened = purchasing
        .get_order(db, manager, COMPANY, filled.id)
        .await?
        .ok_or(Error::Internal)?;
    let left = reopened
        .lines
        .iter()
        .find(|line| line.id == filled_line.id)
        .ok_or(Error::Internal)?;
    println!(
        "posted return {} left received {} and order {}",
        posted.return_number,
        left.received_quantity,
        reopened.status.as_str()
    );
    if left.received_quantity != Decimal::new(6, 0)
        || reopened.status.as_str() != "partially_received"
    {
        return Err(Error::Internal);
    }
    show(
        "manager returns more than remains",
        purchasing
            .create_return(
                db,
                manager,
                COMPANY,
                &NewGoodsReturn {
                    order_id: Some(filled.id),
                    reason: "Too many".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: filled_line.id,
                        quantity: "100".into(),
                    }],
                },
            )
            .await,
    );

    define(db, services, manager, "purchase_request", "site_note").await?;
    define(db, services, manager, "purchase_order", "site_note").await?;
    let mut fields = serde_json::Map::new();
    fields.insert("site_note".into(), json!("bay 2"));
    let request = saved(show(
        "manager drafts a request with a custom field",
        purchasing
            .create_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    title: "Mill north stock".into(),
                    custom_fields: fields.clone(),
                    ..NewRequest::default()
                },
            )
            .await,
    ))?;
    println!(
        "request custom fields: {}",
        Value::Object(request.custom_fields.clone())
    );
    if request
        .custom_fields
        .get("site_note")
        .and_then(Value::as_str)
        != Some("bay 2")
    {
        return Err(Error::Internal);
    }
    let mut unknown = serde_json::Map::new();
    unknown.insert("not_a_field".into(), json!("x"));
    show(
        "manager sets a custom field that is not defined",
        purchasing
            .create_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    title: "Unknown field".into(),
                    custom_fields: unknown,
                    ..NewRequest::default()
                },
            )
            .await,
    );
    let order = saved(show(
        "manager drafts an order with a custom field",
        purchasing
            .create_order(
                db,
                manager,
                COMPANY,
                &NewOrder {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    custom_fields: fields,
                    lines: vec![NewOrderLine {
                        description: "Noted bolt".into(),
                        quantity: "1".into(),
                        unit: "pcs".into(),
                        unit_price: "1".into(),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await,
    ))?;
    println!(
        "order custom fields: {}",
        Value::Object(order.custom_fields)
    );
    let mut carried = serde_json::Map::new();
    carried.insert("site_note".into(), json!("bay 3"));
    let noted = saved(show(
        "manager drafts a request with a line and a custom field",
        purchasing
            .create_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    title: "Noted stock".into(),
                    currency_code: "MYR".into(),
                    needed_on: "2026-12-04".into(),
                    lines: vec![
                        NewRequestLine {
                            external_item_ref: "MILL-NORTH".into(),
                            estimated_unit_price: "20".into(),
                            description: "Agreed bolt".into(),
                            quantity: "150".into(),
                            unit: "pcs".into(),
                        },
                        NewRequestLine {
                            external_item_ref: "MILL-OLD".into(),
                            estimated_unit_price: "7".into(),
                            description: "Estimated bolt".into(),
                            quantity: "2".into(),
                            unit: "pcs".into(),
                        },
                        NewRequestLine {
                            description: "Noted bolt".into(),
                            quantity: "2".into(),
                            unit: "pcs".into(),
                            ..NewRequestLine::default()
                        },
                    ],
                    custom_fields: carried,
                    ..NewRequest::default()
                },
            )
            .await,
    ))?;
    saved(show(
        "manager confirms the noted request",
        purchasing
            .submit_request(db, manager, COMPANY, noted.id)
            .await,
    ))?;
    let ordered = saved(show(
        "manager orders the noted request",
        purchasing
            .create_order_from_request(
                db,
                manager,
                COMPANY,
                noted.id,
                &OrderFromRequest {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    ..OrderFromRequest::default()
                },
            )
            .await,
    ))?;
    println!(
        "order from request custom fields: {}",
        Value::Object(ordered.custom_fields.clone())
    );
    assert_eq!(ordered.expected_on, noted.needed_on);
    assert_eq!(ordered.lines[0].requested_on, noted.needed_on);
    assert_eq!(ordered.lines[0].confirmed_on, None);
    assert_eq!(ordered.lines[0].price_agreement_id, Some(bulk.id));
    assert_eq!(ordered.lines[0].unit_price, Decimal::new(10, 0));
    assert_eq!(ordered.lines[1].price_agreement_id, None);
    assert_eq!(ordered.lines[1].unit_price, Decimal::new(7, 0));
    assert_eq!(ordered.lines[2].unit_price, Decimal::ZERO);
    if !ordered.custom_fields.is_empty() {
        return Err(Error::Internal);
    }

    // Prove RequestSubmitGuard blocks submission on refusal and admits when clean.
    GUARD_ACTIVE.store(true, Ordering::Relaxed);
    let blocked = saved(show(
        "manager drafts a guarded request",
        purchasing
            .create_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    title: "Guarded stock".into(),
                    lines: vec![NewRequestLine {
                        description: "Guarded item".into(),
                        external_item_ref: "GUARD-BLOCK".into(),
                        quantity: "1".into(),
                        unit: "pcs".into(),
                        ..NewRequestLine::default()
                    }],
                    ..NewRequest::default()
                },
            )
            .await,
    ))?;
    let submit_outcome = purchasing
        .submit_request(db, manager, COMPANY, blocked.id)
        .await?;
    GUARD_ACTIVE.store(false, Ordering::Relaxed);
    match &submit_outcome {
        Outcome::Refused(Refusal::SubmitRefused(msg)) if msg.contains("GUARD-BLOCK") => {
            println!("submit guard refused as expected: {msg}");
        }
        other => {
            println!("expected submit guard refusal, got {other:?}");
            return Err(Error::Internal);
        }
    }
    saved(show(
        "manager submits the request after the guard allows it",
        purchasing
            .submit_request(db, manager, COMPANY, blocked.id)
            .await,
    ))?;
    saved(show(
        "manager cancels the walkthrough guarded request",
        purchasing
            .cancel_request(db, manager, COMPANY, blocked.id, "Guard proof complete.")
            .await,
    ))?;
    Ok(())
}

async fn define(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    record_type: &str,
    key: &str,
) -> Result<()> {
    let fields =
        services.get::<bilibi_custom_fields::CustomFields>(bilibi_custom_fields::SERVICE)?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(
            client,
            Context::user(
                scope.tenant(),
                scope.user(),
                "supply_chain.purchasing.custom_field.define",
            ),
        )
        .await?;
    let defined = fields
        .define(
            &mut tx,
            scope,
            &bilibi_custom_fields::NewField {
                record_type: record_type.into(),
                key: key.into(),
                label: "Site note".into(),
                kind: "text".into(),
                ..bilibi_custom_fields::NewField::default()
            },
        )
        .await?;
    match defined {
        Ok(field) => {
            tx.commit().await?;
            println!("defined custom field {record_type}.{}", field.key);
            Ok(())
        }
        Err(errors) => {
            println!("custom field {record_type}.{key} refused: {errors:?}");
            Err(Error::Internal)
        }
    }
}
