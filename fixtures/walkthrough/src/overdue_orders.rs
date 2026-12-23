//! Verifies overdue purchase order detection, the `Delivery: Overdue` filter,
//! and the `Overdue` badge on both the list and detail pages.
use super::{order_line, saved, show, COMPANY};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    ListBrowse, NewOrder, Order, OrderStatus, Purchasing, ReceiptLine,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use jiff::{tz::TimeZone, Timestamp, ToSpan};
use rust_decimal::Decimal;
use std::collections::HashMap;

fn check(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        eprintln!("overdue orders walkthrough failed: {message}");
        Err(Error::Internal)
    }
}

async fn draft_order(
    db: &mut Db,
    purchasing: &Purchasing,
    scope: &Scope,
    supplier_id: i64,
    reference: &str,
    description: &str,
    expected_on: &str,
) -> Result<Order> {
    saved(show(
        reference,
        purchasing
            .create_order(
                db,
                scope,
                COMPANY,
                &NewOrder {
                    supplier_id: Some(supplier_id),
                    currency_code: "MYR".into(),
                    reference: reference.into(),
                    expected_on: expected_on.into(),
                    lines: vec![order_line(description, "10", "pcs", "5.00", None)],
                    ..NewOrder::default()
                },
            )
            .await,
    ))
}

async fn send_order(
    db: &mut Db,
    purchasing: &Purchasing,
    manager: &Scope,
    admin: &Scope,
    order_id: i64,
    label: &str,
) -> Result<Order> {
    saved(show(
        &format!("submit {label}"),
        purchasing
            .submit_order(db, manager, COMPANY, order_id)
            .await,
    ))?;
    saved(show(
        &format!("approve {label}"),
        purchasing
            .approve_order(db, admin, COMPANY, order_id, "")
            .await,
    ))?;
    saved(show(
        &format!("send {label}"),
        purchasing.send_order(db, manager, COMPANY, order_id).await,
    ))
}

async fn render_page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
    path: HashMap<String, String>,
    query: HashMap<String, String>,
) -> Result<String> {
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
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

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    purchasing: &Purchasing,
    manager: &Scope,
    admin: &Scope,
) -> Result<()> {
    let supplier = purchasing
        .list_suppliers(db, manager, COMPANY, true)
        .await?
        .first()
        .map(|s| s.id)
        .ok_or(Error::Internal)?;
    let today = Timestamp::now().to_zoned(TimeZone::UTC).date();
    let past = today.checked_sub(7.days()).unwrap_or(today).to_string();
    let future = today.checked_add(7.days()).unwrap_or(today).to_string();

    let overdue_sent = draft_order(
        db,
        purchasing,
        manager,
        supplier,
        "PO-LATE-SENT",
        "Late steel bolt",
        &past,
    )
    .await?;
    let overdue_sent = send_order(
        db,
        purchasing,
        manager,
        admin,
        overdue_sent.id,
        "PO-LATE-SENT",
    )
    .await?;

    let overdue_partial = draft_order(
        db,
        purchasing,
        manager,
        supplier,
        "PO-LATE-PARTIAL",
        "Late copper pipe",
        &past,
    )
    .await?;
    let overdue_partial = send_order(
        db,
        purchasing,
        manager,
        admin,
        overdue_partial.id,
        "PO-LATE-PARTIAL",
    )
    .await?;
    let partial_line_id = overdue_partial
        .lines
        .first()
        .map(|line| line.id)
        .ok_or(Error::Internal)?;
    let overdue_partial = saved(show(
        "partially receive PO-LATE-PARTIAL",
        purchasing
            .record_receipt(
                db,
                manager,
                COMPANY,
                overdue_partial.id,
                &[ReceiptLine {
                    line_id: partial_line_id,
                    quantity: Decimal::from(4),
                }],
                Decimal::ZERO,
            )
            .await,
    ))?;

    let future_sent = draft_order(
        db,
        purchasing,
        manager,
        supplier,
        "PO-FUTURE-SENT",
        "Future steel bolt",
        &future,
    )
    .await?;
    let future_sent = send_order(
        db,
        purchasing,
        manager,
        admin,
        future_sent.id,
        "PO-FUTURE-SENT",
    )
    .await?;

    let draft_past = draft_order(
        db,
        purchasing,
        manager,
        supplier,
        "PO-LATE-DRAFT",
        "Draft steel bolt",
        &past,
    )
    .await?;

    let cancelled_past = draft_order(
        db,
        purchasing,
        manager,
        supplier,
        "PO-LATE-CANCELLED",
        "Cancelled steel bolt",
        &past,
    )
    .await?;
    let cancelled_past = saved(show(
        "cancel PO-LATE-CANCELLED",
        purchasing
            .cancel_order(
                db,
                manager,
                COMPANY,
                cancelled_past.id,
                "cancelled in walkthrough",
            )
            .await,
    ))?;

    let closed_past = draft_order(
        db,
        purchasing,
        manager,
        supplier,
        "PO-LATE-CLOSED",
        "Closed steel bolt",
        &past,
    )
    .await?;
    let closed_past = send_order(
        db,
        purchasing,
        manager,
        admin,
        closed_past.id,
        "PO-LATE-CLOSED",
    )
    .await?;
    let closed_past = saved(show(
        "close PO-LATE-CLOSED",
        purchasing
            .close_order(
                db,
                manager,
                COMPANY,
                closed_past.id,
                "closed in walkthrough",
            )
            .await,
    ))?;

    check(
        overdue_sent.is_overdue_on(today),
        "past-dated sent PO must be overdue",
    )?;
    check(
        overdue_partial.status == OrderStatus::PartiallyReceived
            && overdue_partial.is_overdue_on(today),
        "past-dated partially received PO must be overdue",
    )?;
    check(
        !future_sent.is_overdue_on(today),
        "future-dated sent PO must not be overdue",
    )?;
    check(
        !draft_past.is_overdue_on(today),
        "past-dated draft PO must not be overdue",
    )?;
    check(
        !cancelled_past.is_overdue_on(today),
        "past-dated cancelled PO must not be overdue",
    )?;
    check(
        !closed_past.is_overdue_on(today),
        "past-dated closed PO must not be overdue",
    )?;

    let browse = ListBrowse {
        search: String::new(),
        sort: "number".into(),
        descending: true,
        offset: 0,
        limit: 100,
    };
    let page = purchasing
        .browse_orders(db, manager, &[COMPANY], None, Some(today), &browse)
        .await?;
    let ids: Vec<i64> = page.rows.iter().map(|order| order.id).collect();
    check(
        ids.contains(&overdue_sent.id) && ids.contains(&overdue_partial.id),
        "overdue browse must include overdue sent and partially received POs",
    )?;
    check(
        !ids.contains(&future_sent.id)
            && !ids.contains(&draft_past.id)
            && !ids.contains(&cancelled_past.id)
            && !ids.contains(&closed_past.id),
        "overdue browse must exclude future, draft, cancelled and closed POs",
    )?;

    let sent_overdue = purchasing
        .browse_orders(
            db,
            manager,
            &[COMPANY],
            Some(OrderStatus::Sent),
            Some(today),
            &browse,
        )
        .await?;
    let sent_ids: Vec<i64> = sent_overdue.rows.iter().map(|order| order.id).collect();
    check(
        sent_ids.contains(&overdue_sent.id) && !sent_ids.contains(&overdue_partial.id),
        "status + overdue browse must narrow to sent overdue POs",
    )?;

    let list_html = render_page(
        db,
        services,
        manager,
        "orders",
        HashMap::new(),
        HashMap::from([
            ("company".into(), COMPANY.to_string()),
            ("delivery".into(), "overdue".into()),
        ]),
    )
    .await?;
    check(
        list_html.contains("order-delivery-filter")
            && list_html.contains("PO-LATE-SENT")
            && list_html.contains("PO-LATE-PARTIAL")
            && list_html.contains(">Overdue<"),
        "orders list with delivery=overdue must render filter, overdue POs and Overdue badge",
    )?;
    check(
        !list_html.contains("PO-FUTURE-SENT")
            && !list_html.contains("PO-LATE-DRAFT")
            && !list_html.contains("PO-LATE-CANCELLED")
            && !list_html.contains("PO-LATE-CLOSED"),
        "orders list with delivery=overdue must exclude non-overdue POs",
    )?;

    for (order, expect_overdue, name) in [
        (&overdue_sent, true, "overdue sent detail"),
        (&overdue_partial, true, "overdue partially received detail"),
        (&future_sent, false, "future sent detail"),
        (&draft_past, false, "past draft detail"),
        (&cancelled_past, false, "past cancelled detail"),
        (&closed_past, false, "past closed detail"),
    ] {
        let html = render_page(
            db,
            services,
            manager,
            "order",
            HashMap::from([("id".into(), order.id.to_string())]),
            HashMap::new(),
        )
        .await?;
        check(
            html.contains(">Overdue<") == expect_overdue,
            &format!("{name}: expected Overdue badge = {expect_overdue}"),
        )?;
    }

    println!(
        "overdue POs: open /supply-chain/purchase-orders?delivery=overdue to see PO #{} and PO #{}.",
        overdue_sent.order_number, overdue_partial.order_number
    );
    Ok(())
}
