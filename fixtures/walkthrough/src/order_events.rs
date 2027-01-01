//! S7 running-stack evidence. Only disposable fixtures; business writes use
//! the public facade, SQL observes the outbox and injects deliberate failures.
use super::{
    decimal, order_line, overdue_orders::render_page, price_limits::tier, tax_code, COMPANY,
};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    NewGoodsReturn, NewOrder, Order, OrderAmendment, OrderStatus, Outcome, Purchasing, ReceiptLine,
    ReturnLineInput,
};
use bilibi_tenancy::Scope;
use serde_json::Value;
use std::collections::HashMap;

fn check(holds: bool, label: &str) -> Result<()> {
    if !holds {
        eprintln!("S7 FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("S7 OK: {label}");
    Ok(())
}
fn kept<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(record) => Ok(record),
        _ => Err(Error::Invalid),
    }
}
pub(super) async fn facts(db: &Db, order: i64, suffix: &str) -> Result<Vec<Value>> {
    Ok(db.get().await?.query(
        "SELECT payload FROM base_events WHERE publisher='supply_chain/purchasing' AND subject=$1 AND name=$2 ORDER BY id",
        &[&format!("order:{order}"), &format!("supply_chain/purchasing.{suffix}")],
    ).await?.iter().map(|r| r.get(0)).collect())
}
async fn evidence(db: &Db, order: i64) -> Result<Value> {
    Ok(db.get().await?.query_one(
        "SELECT jsonb_build_array(to_jsonb(o), \
         (SELECT jsonb_agg(to_jsonb(l) ORDER BY id) FROM supply_chain_purchasing_order_lines l WHERE order_id=o.id), \
         (SELECT count(*) FROM supply_chain_purchasing_order_events), \
         (SELECT count(*) FROM supply_chain_purchasing_order_amendments), \
         (SELECT count(*) FROM base_audit_mutations), (SELECT count(*) FROM base_audit_actions), \
         (SELECT count(*) FROM base_events)) FROM supply_chain_purchasing_orders o WHERE id=$1",
        &[&order],
    ).await?.get(0))
}

pub(super) async fn run(
    services: &Services,
    db: &mut Db,
    manager: &Scope,
    admin: &Scope,
    viewer: &Scope,
) -> Result<()> {
    let p = services.get::<Purchasing>(bilibi_supply_chain_purchasing::SERVICE)?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let suppliers = p.list_suppliers(db, manager, COMPANY, true).await?;
    let party = &suppliers[0];
    let supplier = party.id;
    let tax = kept(
        p.create_tax_code(db, manager, COMPANY, &tax_code("EV6", "Event tax", "6"))
            .await?,
    )?;
    for (min, max, price) in [("1", "3", "20"), ("3", "", "17.1250")] {
        let agreement = tier(supplier, "EV-A", min, max, price);
        kept(
            p.create_price_agreement(db, manager, COMPANY, &agreement)
                .await?,
        )?;
    }
    let mut input = NewOrder {
        supplier_id: Some(supplier),
        currency_code: "MYR".into(),
        reference: "S7".into(),
        expected_on: "2027-01-15".into(),
        lines: vec![
            order_line("Order event item A", "3.2500", "box", "", Some(tax.id)),
            order_line("Order event item B", "7.1250", "unit", "0.0625", None),
        ],
        ..NewOrder::default()
    };
    input.lines[0].external_item_ref = "EV-A".into();
    input.lines[0].requested_on = Some("2027-01-10".into());
    input.lines[0].confirmed_on = Some("2027-01-12".into());
    input.lines[0].already_billed_quantity = "1.125".into();
    let draft = kept(p.create_order(db, manager, COMPANY, &input).await?)?;
    input.lines[0].already_billed_quantity.clear();
    check(
        facts(db, draft.id, "order_status_changed")
            .await?
            .is_empty(),
        "draft creation publishes no transition",
    )?;
    crate::order_review::publish_rule(db, services, admin, COMPANY).await?;
    kept(p.submit_order(db, manager, COMPANY, draft.id).await?)?;
    let before = evidence(db, draft.id).await?;
    check(
        crate::order_review::vote(db, services, manager, COMPANY, draft.id, true, "")
            .await
            .is_err(),
        "submitter cannot approve",
    )?;
    check(
        matches!(
            crate::order_review::vote(db, services, viewer, COMPANY, draft.id, true, "").await,
            Err(Error::Forbidden)
        ),
        "missing capability cannot approve",
    )?;
    check(
        before == evidence(db, draft.id).await?,
        "refusals create no order, history, audit or outbox change",
    )?;
    let approved =
        crate::order_review::vote(db, services, admin, COMPANY, draft.id, true, "S7 approval")
            .await?;
    let approval = facts(db, draft.id, "order_approved").await?;
    check(
        party.party_id.is_some()
            && approval.iter().all(|part| {
                part["supplier_id"] == supplier
                    && part["supplier_party_kind"].as_str() == party.party_kind.as_deref()
                    && part["supplier_party_id"].as_i64() == party.party_id
            }),
        "each approval part identifies the supplier by its Core party",
    )?;
    check(
        approval.len() == 2
            && approval[0]["lines"][0]["id"] == approved.lines[0].id
            && decimal(approval[0]["lines"][0]["quantity"].as_str().unwrap_or(""))
                == decimal("3.25")
            && decimal(approval[0]["lines"][0]["unit_price"].as_str().unwrap_or(""))
                == decimal("17.125")
            && approval[1]["lines"][0]["id"] == approved.lines[1].id
            && approval[1]["lines"][0]["currency_code"] == "MYR",
        "approval emits two asymmetric exact-decimal line facts",
    )?;
    check(
        approval
            .iter()
            .all(|part| part["expected_on"] == "2027-01-15")
            && approval[0]["lines"][0]["external_item_ref"] == "EV-A"
            && approval[0]["lines"][0]["requested_on"] == "2027-01-10"
            && approval[0]["lines"][0]["confirmed_on"] == "2027-01-12"
            && approval[1]["lines"][0].get("external_item_ref") == Some(&Value::Null),
        "approval carries each line's own item reference and delivery dates",
    )?;
    let html = render_page(
        db,
        services,
        manager,
        "order",
        HashMap::from([("id".into(), approved.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        approved.lines[0].price_agreement_id.is_some()
            && html.contains(">MYR 55.66<")
            && html.contains(">MYR 0.45<")
            && html.contains("MYR 56.11")
            && html.contains("MYR 3.34")
            && html.contains("MYR 59.45"),
        "order page shows discounted lines of 55.66 and 0.45, tax of 3.34 and a total of 59.45",
    )?;
    check(
        approval
            .iter()
            .all(|part| matches_snapshot(part, &approved, &[&approved])),
        "approval parts match the order page for a quantity discount, rounding and tax",
    )?;

    check(
        approval[0]["lines"][0]["already_billed_quantity"]
            .as_str()
            .is_some_and(|s| decimal(s) == decimal("1.125"))
            && approval[1]["lines"][0]["already_billed_quantity"]
                .as_str()
                .is_some_and(|s| decimal(s).is_zero()),
        "approval keeps billing history on its own line and defaults the other to zero",
    )?;
    let amendment = OrderAmendment {
        reason: "S7 header correction".into(),
        notes: Some("Delivery instructions corrected".into()),
        lines: input.lines.clone(),
        ..OrderAmendment::default()
    };
    let mut swapped = amendment.clone();
    swapped.lines.swap(0, 1);
    check(
        matches!(
            p.amend_order(db, manager, COMPANY, draft.id, &swapped)
                .await?,
            Outcome::Refused(_)
        ),
        "reordering cannot transfer billing history to other goods",
    )?;
    let unchanged = kept(
        p.amend_order(db, manager, COMPANY, draft.id, &amendment)
            .await?,
    )?;
    let header = facts(db, draft.id, "order_amended").await?;
    check(
        unchanged.status == OrderStatus::Approved
            && header.len() == 4
            && header.iter().all(|v| {
                v["order_event_id"].is_null()
                    && v["from_status"] == "approved"
                    && v["order_status"] == "approved"
            })
            && header[0]["lines"][0]["superseded_by_amendment_id"] == unchanged.amendments[0].id
            && header[2]["lines"][0]["superseded_by_amendment_id"].is_null()
            && facts(db, draft.id, "order_approved").await?.len() == 2,
        "header-only amendment supersedes identities without a false approval or status event",
    )?;
    check(
        unchanged.lines[0].already_billed_quantity == decimal("1.125")
            && [0_usize, 2].into_iter().all(|i| {
                header[i]["lines"][0]["already_billed_quantity"]
                    .as_str()
                    .is_some_and(|s| decimal(s) == decimal("1.125"))
            }),
        "an amendment keeps the prior billing on the superseded and replacement lines",
    )?;
    let mut changed = amendment;
    changed.reason = "S7 quantity correction".into();
    changed.lines[0].quantity = "4.5001".into();
    changed.lines[1].external_item_ref = "Ev-B/02".into();
    let amended = kept(
        p.amend_order(db, manager, COMPANY, draft.id, &changed)
            .await?,
    )?;
    let changes = facts(db, draft.id, "order_amended").await?;
    check(
        amended.status == OrderStatus::Submitted
            && changes.len() == 10
            && changes[4..]
                .iter()
                .all(|v| v["order_status"] == "submitted" && v["part_count"] == 6)
            && changes[8]["lines"][0]["quantity"]
                .as_str()
                .is_some_and(|s| decimal(s) == decimal("4.5001")),
        "changed-line amendment resubmits and snapshots all three retained generations",
    )?;
    check(
        amended.total != approved.total
            && amended.lines[1].external_item_ref.as_deref() == Some("Ev-B/02")
            && changes[4..]
                .iter()
                .all(|part| matches_snapshot(part, &amended, &[&approved, &unchanged, &amended])),
        "amendment parts keep each generation's item reference and amounts",
    )?;
    crate::order_review::vote(
        db,
        services,
        admin,
        COMPANY,
        draft.id,
        true,
        "S7 reapproval",
    )
    .await?;
    kept(p.send_order(db, manager, COMPANY, draft.id).await?)?;
    kept(
        p.close_order(db, manager, COMPANY, draft.id, "S7 closed short")
            .await?,
    )?;
    let statuses = facts(db, draft.id, "order_status_changed").await?;
    check(
        facts(db, draft.id, "order_approved").await?.len() == 8
            && statuses.len() == 28
            && statuses[22..].iter().all(|v| {
                v["order_status"] == "closed"
                    && v["lines"][0]["order_status"] == "closed"
                    && matches_snapshot(v, &amended, &[&approved, &unchanged, &amended])
            }),
        "reapproval, send and close include superseded lines and final order status",
    )?;

    let empty = kept(
        p.create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                lines: vec![],
                ..input.clone()
            },
        )
        .await?,
    )?;
    kept(
        p.cancel_order(db, manager, COMPANY, empty.id, "S7 empty draft")
            .await?,
    )?;
    let cancelled = facts(db, empty.id, "order_status_changed").await?;
    check(
        cancelled.len() == 1
            && cancelled[0]["lines"] == serde_json::json!([])
            && cancelled[0]["total"] == empty.total.to_string()
            && cancelled[0]["part_count"] == 1,
        "empty cancellation emits one empty part",
    )?;

    // Inject a later-part SQL failure, after part 1 was recorded successfully.
    let rollback = kept(p.create_order(db, manager, COMPANY, &input).await?)?;
    kept(p.submit_order(db, manager, COMPANY, rollback.id).await?)?;
    let before = evidence(db, rollback.id).await?;
    let c = bilibi_walkthrough_fixture::checking().await?;
    c.batch_execute("CREATE FUNCTION walkthrough_refuse_order_part() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.publisher='supply_chain/purchasing' AND NEW.payload->>'part_index'='2' THEN RAISE EXCEPTION 'S7 later-part refusal'; END IF; RETURN NEW; END $$; CREATE TRIGGER walkthrough_refuse_order_part BEFORE INSERT ON base_events FOR EACH ROW EXECUTE FUNCTION walkthrough_refuse_order_part()").await?;
    let failure = crate::order_review::vote(
        db,
        services,
        admin,
        COMPANY,
        rollback.id,
        true,
        "S7 forced refusal",
    )
    .await;
    c.batch_execute("DROP TRIGGER walkthrough_refuse_order_part ON base_events; DROP FUNCTION walkthrough_refuse_order_part()").await?;
    check(
        failure.is_err() && before == evidence(db, rollback.id).await?,
        "later-part failure rolls back approval, history, audit and earlier outbox parts",
    )?;

    // A caller-owned receipt closes this order. Reserve the next history ID
    // in this isolated DB to inject a conflicting key before publication.
    crate::order_review::vote(
        db,
        services,
        admin,
        COMPANY,
        rollback.id,
        true,
        "S7 recovered",
    )
    .await?;
    let sent = kept(p.send_order(db, manager, COMPANY, rollback.id).await?)?;
    let receipts: Vec<ReceiptLine> = sent
        .lines
        .iter()
        .map(|l| ReceiptLine {
            line_id: l.id,
            quantity: l.quantity,
        })
        .collect();
    let before = evidence(db, rollback.id).await?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(
            client,
            manager.mutation_context("supply_chain.walkthrough.order_conflict"),
        )
        .await?;
    let next: i64 = tx.sql().query_one("SELECT nextval(pg_get_serial_sequence('supply_chain_purchasing_order_events','id')) + 1", &[]).await?.get(0);
    // This deliberately bad fact is fixture fault injection only and rolls
    // back with the poisoned transaction, along with its audit row.
    services
        .get::<bilibi_events::Events>(bilibi_events::SERVICE)?
        .record(
            &mut tx,
            bilibi_events::NewEvent {
                name: "supply_chain/purchasing.order_status_changed",
                subject: &format!("order:{}", sent.id),
                key: &format!("status:{next}:line:{}", sent.lines[0].id),
                payload: serde_json::json!({}),
            },
        )
        .await?;
    let failure = p
        .record_receipt_in(&mut tx, manager, COMPANY, sent.id, &receipts, decimal("0"))
        .await;
    check(
        matches!(failure, Err(Error::Conflict)),
        "caller-owned receipt hits application-level outbox conflict",
    )?;
    check(
        tx.commit().await.is_err(),
        "catching preflight error cannot commit the caller-owned transaction",
    )?;
    check(
        before == evidence(db, rollback.id).await?,
        "preflight refusal rolls back quantities, closure, history, audit and outbox",
    )?;
    kept(
        p.record_receipt(db, manager, COMPANY, sent.id, &receipts, decimal("0"))
            .await?,
    )?;
    let closed = facts(db, sent.id, "order_status_changed").await?;
    check(
        closed[closed.len() - 2..].iter().all(|v| {
            v["order_status"] == "closed"
                && v["lines"][0]["received_quantity"] == v["lines"][0]["quantity"]
        }),
        "full receipt publishes final quantities with auto-close",
    )?;
    kept(
        p.reverse_receipt(db, manager, COMPANY, sent.id, &receipts, "S7 reversal")
            .await?,
    )?;
    let reopened = facts(db, sent.id, "order_status_changed").await?;
    check(
        reopened[reopened.len() - 2..].iter().all(|v| {
            v["order_status"] == "partially_received"
                && v["lines"][0]["received_quantity"]
                    .as_str()
                    .is_some_and(|s| decimal(s).is_zero())
        }),
        "reopening publishes quantities after reversal, not before",
    )?;
    let count = reopened.len();
    kept(
        p.record_receipt(
            db,
            manager,
            COMPANY,
            sent.id,
            &[
                ReceiptLine {
                    line_id: sent.lines[0].id,
                    quantity: decimal("0.5"),
                },
                ReceiptLine {
                    line_id: sent.lines[1].id,
                    quantity: decimal("2"),
                },
            ],
            decimal("0"),
        )
        .await?,
    )?;
    let partial = facts(db, sent.id, "order_status_changed").await?;
    check(
        partial.len() == count + sent.lines.len()
            && partial[count]["lines"][0]["external_item_ref"] == "EV-A"
            && partial[count..].iter().all(|v| {
                v["order_status"] == "partially_received"
                    && v["from_status"] == "partially_received"
                    && v["order_event_id"].is_null()
                    && v["snapshot_key"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("received:"))
            })
            && decimal(
                partial[count]["lines"][0]["received_quantity"]
                    .as_str()
                    .unwrap_or(""),
            ) == decimal("0.5"),
        "unchanged-status receipt publishes updated received_quantity snapshot",
    )?;

    let ret = kept(
        p.create_return(
            db,
            manager,
            COMPANY,
            &NewGoodsReturn {
                order_id: Some(sent.id),
                reason: "S7 unchanged-status partial return".into(),
                lines: vec![
                    ReturnLineInput {
                        order_line_id: sent.lines[1].id,
                        quantity: "1.2345".into(),
                    },
                    ReturnLineInput {
                        order_line_id: sent.lines[0].id,
                        quantity: "0.25".into(),
                    },
                ],
            },
        )
        .await?,
    )?;
    check(
        facts(db, sent.id, "goods_returned").await?.is_empty(),
        "receipt reversal and draft return publish no goods_returned",
    )?;
    kept(p.submit_return(db, manager, COMPANY, ret.id).await?)?;
    let returned = facts(db, sent.id, "goods_returned").await?;
    check(
        returned.len() == 2
            && ret.lines.iter().all(|line| {
                let Some(order_line) = sent.lines.iter().find(|item| item.id == line.order_line_id)
                else {
                    return false;
                };
                returned.iter().any(|fact| {
                    fact["company_id"] == COMPANY
                        && fact["order_id"] == sent.id
                        && fact["order_line_id"] == line.order_line_id
                        && fact["return_id"] == ret.id
                        && fact["return_number"] == ret.return_number
                        && fact["return_line_id"] == line.id
                        && fact["unit"] == order_line.unit
                        && fact["quantity"]
                            .as_str()
                            .is_some_and(|s| decimal(s) == line.quantity)
                })
            }),
        "each returned line publishes its own quantity and order unit",
    )?;
    let after_return = facts(db, sent.id, "order_status_changed").await?;
    let return_key = format!("return:{}", ret.id);
    check(
        after_return.len() == partial.len() + sent.lines.len()
            && after_return[partial.len()..].iter().all(|v| {
                v["order_status"] == "partially_received"
                    && v["from_status"] == "partially_received"
                    && v["order_event_id"].is_null()
                    && v["snapshot_key"] == return_key
            })
            && decimal(
                after_return[partial.len()]["lines"][0]["received_quantity"]
                    .as_str()
                    .unwrap_or(""),
            ) == decimal("0.25"),
        "unchanged-status purchase return publishes updated net received_quantity snapshot",
    )?;
    check(
        matches!(
            p.submit_return(db, admin, COMPANY, ret.id).await?,
            Outcome::Refused(_)
        ) && facts(db, sent.id, "order_status_changed").await?.len() == after_return.len()
            && facts(db, sent.id, "goods_returned").await? == returned,
        "re-posting a return emits neither a duplicate snapshot nor a second stock movement",
    )?;

    crate::order_review::withdraw_rule(db, services, admin, COMPANY).await?;
    let c = db.get().await?;
    let large: i64 = c.query_one("SELECT count(*) FROM base_events WHERE publisher='supply_chain/purchasing' AND (payload->>'part_count')::integer>100", &[]).await?.get(0);
    check(
        large > 100,
        "existing 101-line Receiving walkthrough also publishes complete bounded order parts",
    )?;
    for row in c.query("SELECT id,name,version,subject,event_key,payload FROM base_events WHERE publisher='supply_chain/purchasing' AND subject=$1 ORDER BY id", &[&format!("order:{}", draft.id)]).await? {
        println!("S7 OUTBOX {} {} v{} {} {} {}", row.get::<_,i64>(0), row.get::<_,String>(1), row.get::<_,i32>(2), row.get::<_,String>(3), row.get::<_,String>(4), row.get::<_,Value>(5));
    }
    println!(
        "S7 complete: approval, amendments, close and failure recovery; order {}",
        draft.id
    );
    Ok(())
}

fn matches_snapshot(part: &Value, current: &Order, generations: &[&Order]) -> bool {
    let line = &part["lines"][0];
    part["subtotal"] == current.subtotal.to_string()
        && part["tax_total"] == current.tax_total.to_string()
        && part["total"] == current.total.to_string()
        && generations
            .iter()
            .flat_map(|order| &order.lines)
            .any(|saved| {
                line["id"] == saved.id
                    && line.get("external_item_ref")
                        == Some(&serde_json::json!(saved.external_item_ref))
                    && line["line_total"] == saved.line_total.to_string()
                    && line["tax_amount"] == saved.tax_amount.to_string()
            })
}
