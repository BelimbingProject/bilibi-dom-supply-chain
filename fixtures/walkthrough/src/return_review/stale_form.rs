//! A refresh after a receipt reversal must not narrow a buyer's return.
use super::{
    check, saved, Db, Decimal, Error, HashMap, NewOrder, Purchasing, ReceiptLine, Result, Scope,
    Services, SERVICE,
};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;

pub(super) async fn check_refresh(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    credential: &str,
    company: i64,
    supplier: i64,
) -> Result<()> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let draft = saved(
        purchasing
            .create_order(
                db,
                scope,
                company,
                &NewOrder {
                    supplier_id: Some(supplier),
                    currency_code: "MYR".into(),
                    lines: vec![
                        crate::order_line("Handle", "2", "pcs", "5", None),
                        crate::order_line("Housing", "2", "pcs", "10", None),
                    ],
                    ..NewOrder::default()
                },
            )
            .await?,
        "draft two-line order",
    )?;
    saved(
        purchasing
            .submit_order(db, scope, company, draft.id)
            .await?,
        "confirm two-line order",
    )?;
    let sent = saved(
        purchasing.send_order(db, scope, company, draft.id).await?,
        "send two-line order",
    )?;
    let lines: Vec<_> = sent
        .lines
        .iter()
        .map(|line| ReceiptLine {
            line_id: line.id,
            quantity: Decimal::ONE,
        })
        .collect();
    saved(
        purchasing
            .record_receipt(db, scope, company, sent.id, &lines[..1], Decimal::ZERO)
            .await?,
        "receive the first item",
    )?;
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let mut live = pages
        .0
        .mount(PageRequest {
            db,
            operation: "returns",
            scope: Some(scope),
            path: &HashMap::new(),
            query: &HashMap::from([("order".into(), sent.id.to_string())]),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let first = format!("return[quantity][{}]", lines[0].line_id);
    let second = format!("return[quantity][{}]", lines[1].line_id);
    let mut input = json!({
        "type": "return_form",
        "return[company_id]": company.to_string(),
        "return[order_number]": sent.order_number.to_string(),
        "return[reason]": "Damaged",
        (&first): "1",
        (&second): "1",
    });
    let initial = live
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Refresh,
        })
        .await?;
    check(
        initial.html.contains(&first) && !initial.html.contains(&second),
        "only received lines appear initially",
    )?;
    saved(
        purchasing
            .record_receipt(db, scope, company, sent.id, &lines, Decimal::ZERO)
            .await?,
        "receive more of the first item and the second item",
    )?;
    let added = live
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Refresh,
        })
        .await?;
    check(
        added.html.contains("Received 2 pcs") && added.html.contains(&second),
        "refresh updates totals and adds newly received lines",
    )?;
    live.update(LiveRequest {
        db,
        scope,
        credential,
        input: LiveInput::Event(&input),
    })
    .await?;
    saved(
        purchasing
            .reverse_receipt(
                db,
                scope,
                company,
                sent.id,
                &lines[1..],
                "Incorrect receipt",
            )
            .await?,
        "reverse second item",
    )?;
    let refreshed = live
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Refresh,
        })
        .await?;
    check(
        refreshed.html.contains(&first)
            && refreshed.html.contains(&second)
            && refreshed.html.contains("Received 0 pcs"),
        "refresh keeps both quantity fields",
    )?;
    input["type"] = json!("save_return");
    let refused = live
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&input),
        })
        .await?;
    check(
        refused.redirect.is_none() && refused.html.contains("received quantity still available"),
        "locked save refuses the entire stale return",
    )?;
    input
        .as_object_mut()
        .ok_or(Error::Internal)?
        .remove(&second);
    let incomplete = live
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&input),
        })
        .await?;
    check(
        incomplete.redirect.is_none() && incomplete.html.contains("missing quantity"),
        "a missing quantity cannot narrow the return",
    )?;
    let any: bool = db.get().await?.query_one(
        "SELECT EXISTS (SELECT 1 FROM supply_chain_purchasing_returns WHERE company_id=$1 AND order_id=$2)",
        &[&company, &sent.id],
    ).await?.get(0);
    check(!any, "no partial return was saved")
}
