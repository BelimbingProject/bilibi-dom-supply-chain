//! H7 running-service specimen on disposable walkthrough data. Real sessions,
//! registry, dry runs, facades and audit; never prints credentials.
use bilibi_agent_api::{
    plans::{CommitReview, PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, Outcome, Purchasing, RequestQuery, RequestStatus, TaxCodeChanges,
    MANAGE_ORDERS, VIEW,
};
use bilibi_tenancy::{ProofFuture, Scope};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const KEY: &str = "supply_chain.purchasing.order.amend";

pub(super) struct Browser<'a> {
    pub(super) sessions: &'a Sessions,
    pub(super) token: &'a str,
}
impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.sessions.hold(tx, self.token).await?,
                credential_binding: format!("browser:{}", self.token),
            })
        })
    }
}
fn saved<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(record) => Ok(record),
        other => Err(format!(
            "expected saved record, got {}",
            match other {
                Outcome::Refused(reason) => reason.text(),
                _ => "company archived".into(),
            }
        )
        .into()),
    }
}
async fn preview(
    db: &mut bilibi_database::Db,
    plans: &Plans,
    browser: &Browser<'_>,
    operations: &[PlannedOperation],
) -> Result<Value> {
    let plan = plans.preview(db, browser, operations).await?;
    println!("H7 review: {plan}");
    Ok(plan)
}

/// Use the text review path. Only the plan key travels alongside the
/// original operations. Copying a preview field would hide a broken review.
pub(super) async fn commit_review(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    authority: &dyn PlanAuthority,
    operations: &[PlannedOperation],
    preview: &Value,
) -> bilibi_agent_api::Result<Value> {
    assert_eq!(preview["valid"], true);
    assert_eq!(preview["operations"], json!(operations));
    for step in preview["results"].as_array().expect("review steps") {
        assert!(step["preview"]["result"].get("expected").is_none());
    }
    plans
        .commit_with_review_for_door(
            db,
            scope,
            authority,
            operations,
            CommitReview::Standard,
            preview["request_key"].as_str().expect("missing plan key"),
        )
        .await
        .map_err(bilibi_agent_api::DoorError::into_error)
}

async fn state(db: &Db, id: i64) -> Result<()> {
    let row = db.get().await?.query_one(
        "SELECT status,amendment_count,notes,(SELECT count(*) FROM supply_chain_purchasing_order_lines WHERE order_id=o.id AND superseded_by_amendment_id IS NULL),(SELECT count(*) FROM supply_chain_purchasing_order_amendments WHERE order_id=o.id),(SELECT count(*) FROM base_audit_mutations WHERE auditable_type='supply_chain.purchasing.order_amendment' AND tenant_id=1) FROM supply_chain_purchasing_orders o WHERE tenant_id=1 AND company_id=1 AND id=$1", &[&id],
    ).await?;
    println!(
        "H7 state: status={} count={} notes={:?} current_lines={} amendments={} tenant_amendment_audits={}",
        row.get::<_, String>(0),
        row.get::<_, i32>(1),
        row.get::<_, Option<String>>(2),
        row.get::<_, i64>(3),
        row.get::<_, i64>(4),
        row.get::<_, i64>(5)
    );
    Ok(())
}

fn receiving_saved<T>(outcome: bilibi_supply_chain_receiving::Outcome<T>) -> Result<T> {
    match outcome {
        bilibi_supply_chain_receiving::Outcome::Saved(record) => Ok(record),
        bilibi_supply_chain_receiving::Outcome::Refused(reason) => {
            Err(format!("expected saved receipt, got {}", reason.text()).into())
        }
        bilibi_supply_chain_receiving::Outcome::CompanyArchived => Err("company archived".into()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn receive_only_reversal(
    db: &mut Db,
    services: &Services,
    purchasing: &Purchasing,
    admin: &Scope,
    plans: &Plans,
    grants: &Grants,
    browser: &Browser<'_>,
    manager: &Scope,
    supplier_id: i64,
) -> Result<()> {
    let receiving = services
        .get::<bilibi_supply_chain_receiving::Receiving>(bilibi_supply_chain_receiving::SERVICE)?;
    let order = saved(
        purchasing
            .create_order(
                db,
                manager,
                1,
                &NewOrder {
                    supplier_id: Some(supplier_id),
                    currency_code: "MYR".into(),
                    reference: "H7 receive-only reversal".into(),
                    lines: vec![NewOrderLine {
                        description: "Seal".into(),
                        quantity: "10".into(),
                        unit: "pcs".into(),
                        unit_price: "4".into(),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await?,
    )?;
    saved(purchasing.submit_order(db, manager, 1, order.id).await?)?;
    let order = saved(purchasing.send_order(db, manager, 1, order.id).await?)?;
    let receipt = receiving_saved(
        receiving
            .create_receipt(
                db,
                manager,
                1,
                &bilibi_supply_chain_receiving::NewReceipt {
                    order_id: order.id,
                    lines: vec![bilibi_supply_chain_receiving::NewReceiptLine {
                        order_line_id: order.lines[0].id,
                        received_quantity: "4".into(),
                        ..bilibi_supply_chain_receiving::NewReceiptLine::default()
                    }],
                    ..bilibi_supply_chain_receiving::NewReceipt::default()
                },
            )
            .await?,
    )?;
    let posted = receiving_saved(receiving.post_receipt(db, manager, 1, receipt.id).await?)?;
    let denied: Vec<&str> = bilibi_supply_chain_purchasing::CAPABILITIES
        .into_iter()
        .filter(|cap| *cap != bilibi_supply_chain_purchasing::RECEIVE_ORDERS)
        .chain(
            bilibi_supply_chain_receiving::CAPABILITIES
                .into_iter()
                .filter(|cap| {
                    *cap != bilibi_supply_chain_receiving::VIEW
                        && *cap != bilibi_supply_chain_receiving::POST_RECEIPTS
                }),
        )
        .collect();
    for cap in &denied {
        grants
            .set_direct(
                db,
                admin,
                manager.user(),
                cap,
                Some(bilibi_authz::grants::Direct::Deny),
            )
            .await?;
    }
    let outcome: Result<()> = async {
        if !matches!(
            purchasing.get_order(db, manager, 1, order.id).await,
            Err(bilibi_database::Error::Forbidden)
        ) {
            return Err("receive-only actor still held purchasing.view".into());
        }
        let ops = [PlannedOperation {
            key: "supply_chain.receiving.receipt.reverse".into(),
            input: json!({
                "company_id": 1,
                "receipt_id": posted.id,
                "reason": "Receive-only reversal"
            }),
        }];
        grants
            .set_direct(
                db,
                admin,
                manager.user(),
                bilibi_supply_chain_purchasing::RECEIVE_ORDERS,
                Some(bilibi_authz::grants::Direct::Deny),
            )
            .await?;
        let no_receive_preview = preview(db, plans, browser, &ops).await?;
        let no_receive_commit = plans.commit(db, manager, browser, &ops).await;
        grants
            .set_direct(
                db,
                admin,
                manager.user(),
                bilibi_supply_chain_purchasing::RECEIVE_ORDERS,
                None,
            )
            .await?;
        if no_receive_preview["valid"] != false || no_receive_commit.is_ok() {
            return Err("reversal without purchasing.orders.receive was not refused".into());
        }
        let rev_preview = preview(db, plans, browser, &ops).await?;
        if rev_preview["valid"] != true {
            return Err(format!("receive-only reversal preview failed: {rev_preview}").into());
        }
        let committed = plans.commit(db, manager, browser, &ops).await?;
        let record = &committed["results"][0]["result"]["result"]["record"];
        let reversal_id = record["id"].as_i64().ok_or("missing reversal receipt id")?;
        if record["kind"] != "reversal"
            || record["status"] != "posted"
            || record["order_id"] != order.id
        {
            return Err(format!("unexpected reversal record: {record}").into());
        }
        let original = receiving
            .get_receipt(db, manager, 1, posted.id)
            .await?
            .ok_or("posted receipt missing after reversal")?;
        if original.reversed_by_receipt_id != Some(reversal_id) {
            return Err("posted receipt missing reversal link".into());
        }
        let updated_order = purchasing
            .get_order(db, admin, 1, order.id)
            .await?
            .ok_or("order missing after reversal")?;
        if updated_order.lines[0].received_quantity != rust_decimal::Decimal::ZERO {
            return Err("receive-only reversal did not take back order received quantity".into());
        }
        Ok(())
    }
    .await;
    for cap in &denied {
        grants
            .set_direct(db, admin, manager.user(), cap, None)
            .await?;
    }
    outcome
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    purchasing: &Purchasing,
    admin: &Scope,
) -> Result<()> {
    let accounts = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let login = accounts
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
    let supplier = purchasing
        .list_suppliers(db, &manager, 1, true)
        .await?
        .remove(0);
    let tax = purchasing
        .list_tax_codes(db, &manager, 1, true)
        .await?
        .into_iter()
        .find(|tax| tax.code == "SST-10")
        .ok_or("missing tax code")?;
    let draft = saved(
        purchasing
            .create_order(
                db,
                &manager,
                1,
                &NewOrder {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    reference: "H7".into(),
                    expected_on: "2026-12-01".into(),
                    notes: "Keep this unless supplied".into(),
                    lines: vec![NewOrderLine {
                        description: "Bracket".into(),
                        requested_on: Some("2026-12-04".into()),
                        confirmed_on: Some("2026-12-06".into()),
                        quantity: "2.5".into(),
                        unit: "pcs".into(),
                        unit_price: "3.2".into(),
                        tax_code_id: Some(tax.id),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await?,
    )?;
    crate::order_review::publish_rule(db, services, admin, 1).await?;
    saved(purchasing.submit_order(db, &manager, 1, draft.id).await?)?;
    let approver_login = accounts
        .login(
            db,
            "admin@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let approver = sessions
        .check(&**db.get().await?, &approver_login.token)
        .await?;
    let approval_browser = Browser {
        sessions: &sessions,
        token: &approver_login.token,
    };
    let order_revision = async |db: &mut Db, scope: &Scope, status: &str| -> Result<Value> {
        let listed = registry
            .read(
                db,
                scope,
                "supply_chain.purchasing.order.list",
                &json!({"company_id": 1, "status": status}),
            )
            .await?;
        let row = listed["result"]["records"]
            .as_array()
            .ok_or("order list missing")?
            .iter()
            .find(|row| row["id"] == draft.id)
            .ok_or("order missing from status list")?;
        Ok(row["revision"].clone())
    };
    let engine = services.get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?;
    let approval = async |db: &mut Db, key_tag: &str| -> Result<PlannedOperation> {
        let current = purchasing
            .get_order(db, &approver, 1, draft.id)
            .await?
            .ok_or("order missing")?;
        let req_id = current
            .approval_request_id
            .ok_or("missing approval_request_id")?;
        let item = engine.approval_detail(db, &approver, req_id).await?;
        let stage = &item.request.stages[item.request.stage_index].key;
        let seat = item.seats.first().ok_or("no eligible seat")?;
        Ok(PlannedOperation {
            key: bilibi_supply_chain_purchasing::ORDER_APPROVAL_DECIDE_CONTRACT.into(),
            input: json!({
                "request": req_id,
                "version": item.request.version,
                "subject_version": item.subject_version,
                "routing_version": item.request.routing_version,
                "stage": stage,
                "seat": seat,
                "approve": true,
                "reason": "Within budget",
                "key": format!("h7-decide:{req_id}:{key_tag}"),
                "input": {},
            }),
        })
    };
    let old = [approval(db, "old").await?];
    let reviewed = preview(db, &plans, &approval_browser, &old).await?;
    if reviewed["valid"] != true {
        return Err(format!("approval did not preview: {reviewed}").into());
    }
    crate::order_review::vote(
        db,
        services,
        admin,
        1,
        draft.id,
        false,
        "Review submission again",
    )
    .await?;
    saved(purchasing.submit_order(db, &manager, 1, draft.id).await?)?;
    let stale = plans.commit(db, &approver, &approval_browser, &old).await;
    let resubmitted = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if stale.is_ok() || resubmitted.status != bilibi_supply_chain_purchasing::OrderStatus::Submitted
    {
        return Err("stale approval changed the new submission".into());
    }
    let fresh = approval(db, "fresh").await?;
    plans
        .submit(db, &approver, &approval_browser, &fresh)
        .await?;
    accounts
        .logout(db, &approver_login.token, &approver_login.csrf)
        .await?;

    let operation = |count, quantity: &str, notes: &str| PlannedOperation {
        key: KEY.into(),
        input: json!({"company_id":1,"order_id":draft.id,"expected_amendment_count":count,"reason":" Delivery arrangements ","notes":notes,
            "lines":[{"description":" Bracket ","quantity":quantity,"unit":"pcs","unit_price":"3.2000","tax_code_id":tax.id}]}),
    };
    let send_order = async |db: &mut Db| -> Result<PlannedOperation> {
        Ok(PlannedOperation {
            key: "supply_chain.purchasing.order.send".into(),
            input: json!({"company_id": 1, "order_id": draft.id, "expected_revision": order_revision(db, &manager, "approved").await?}),
        })
    };
    let reviewed_send = [send_order(db).await?];
    let send_preview = preview(db, &plans, &browser, &reviewed_send).await?;
    if send_preview["valid"] != true {
        return Err(format!("send did not preview: {send_preview}").into());
    }
    let ops = [operation(0, "2.5000", " Bay 3 ")];
    let review = preview(db, &plans, &browser, &ops).await?;
    let reviewed = &review["results"][0]["preview"]["result"];
    if reviewed["before"]["lines"][0]["confirmed_on"] != "2026-12-06"
        || reviewed["after"]["lines"][0]["requested_on"] != "2026-12-04"
        || reviewed["after"]["lines"][0]["confirmed_on"] != "2026-12-06"
        || review["valid"] != true
    {
        return Err(format!("header amendment did not preview: {review}").into());
    }
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let denied_review = preview(db, &plans, &browser, &ops).await?;
    let denied_commit = plans.commit(db, &manager, &browser, &ops).await;
    grants
        .set_direct(db, admin, manager.user(), VIEW, None)
        .await?;
    let unchanged = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if denied_review["valid"] != false
        || denied_commit.is_ok()
        || unchanged.amendment_count != 0
        || unchanged.notes != draft.notes
        || unchanged.lines[0].id != draft.lines[0].id
    {
        return Err("amendment without Purchasing view was not refused cleanly".into());
    }
    println!(
        "H7 direct write: {:?}",
        registry.read(db, &manager, KEY, &ops[0].input).await
    );
    let committed = plans.commit(db, &manager, &browser, &ops).await?;
    let body = &committed["results"][0]["result"]["result"]["record"];
    if body["amendment_count"] != 1 || body["notes"] != "Bay 3" {
        return Err(format!("header amendment returned {body}").into());
    }
    let stale_send = plans.commit(db, &manager, &browser, &reviewed_send).await;
    let unchanged = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if stale_send.is_ok()
        || unchanged.status != bilibi_supply_chain_purchasing::OrderStatus::Approved
    {
        return Err("stale send changed the amended order".into());
    }
    println!(
        "H7 replay: {:?}",
        plans.commit(db, &manager, &browser, &ops).await
    );
    state(db, draft.id).await?;

    let pair = [operation(1, "2.5", "First"), operation(1, "2.5", "Second")];
    let _review = preview(db, &plans, &browser, &pair).await?;
    println!(
        "H7 duplicate-order atomic rollback: {:?}",
        plans.commit(db, &manager, &browser, &pair).await
    );
    state(db, draft.id).await?;

    let ops = [operation(1, "2.5", "New tax review")];
    let old_review = preview(db, &plans, &browser, &ops).await?;
    let old_pricing = old_review["results"][0]["preview"]["result"]["pricing_revision"]
        .as_str()
        .ok_or("missing pricing_revision on amendment preview")?
        .to_owned();
    let mut fenced_op = ops[0].clone();
    fenced_op.input["expected_pricing"] = json!(old_pricing);
    let fenced_ops = [fenced_op];
    let fenced_preview = preview(db, &plans, &browser, &fenced_ops).await?;
    if fenced_preview["valid"] != true {
        return Err(format!("fenced amendment preview failed: {fenced_preview}").into());
    }
    saved(
        purchasing
            .update_tax_code(
                db,
                &manager,
                1,
                tax.id,
                &TaxCodeChanges {
                    rate: Some("9".into()),
                    ..TaxCodeChanges::default()
                },
            )
            .await?,
    )?;
    let new_review = preview(db, &plans, &browser, &ops).await?;
    if new_review["valid"] != true || old_review["results"] == new_review["results"] {
        return Err("the changed tax rate must change the price in the review".into());
    }
    let stale_pricing = plans.commit(db, &manager, &browser, &fenced_ops).await;
    let unchanged_tax = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if stale_pricing.is_ok() || unchanged_tax.amendment_count != 1 {
        return Err("stale pricing committed amendment after tax rate changed".into());
    }
    println!("H7 the new tax rate changes the reviewed price and refuses stale pricing commit");
    // Also prove order.create pricing fence rejects a tax-rate change between preview and commit.
    let create_op = PlannedOperation {
        key: "supply_chain.purchasing.order.create".into(),
        input: json!({
            "company_id": 1,
            "supplier_id": supplier.id,
            "currency_code": "MYR",
            "lines": [{
                "description": "Priced bracket",
                "quantity": "2",
                "unit": "pcs",
                "unit_price": "10",
                "tax_code_id": tax.id
            }]
        }),
    };
    let create_review = preview(db, &plans, &browser, std::slice::from_ref(&create_op)).await?;
    let create_pricing = create_review["results"][0]["preview"]["result"]["pricing_revision"]
        .as_str()
        .ok_or("missing pricing_revision on order.create preview")?
        .to_owned();
    let mut fenced_create = create_op;
    fenced_create.input["expected_pricing"] = json!(create_pricing);
    let fenced_create_ops = [fenced_create];
    saved(
        purchasing
            .update_tax_code(
                db,
                &manager,
                1,
                tax.id,
                &TaxCodeChanges {
                    rate: Some(tax.rate.to_string()),
                    ..TaxCodeChanges::default()
                },
            )
            .await?,
    )?;
    let stale_create = plans
        .commit(db, &manager, &browser, &fenced_create_ops)
        .await;
    if stale_create.is_ok() {
        return Err("order.create committed with stale expected_pricing".into());
    }
    let approved_request = purchasing
        .list_requests(
            db,
            &manager,
            1,
            RequestQuery {
                status: Some(RequestStatus::Approved),
                ..RequestQuery::default()
            },
        )
        .await?
        .into_iter()
        .find(|req| req.title == "Forklift service")
        .ok_or("missing approved Forklift service request")?;
    let from_req_with_lines = [PlannedOperation {
        key: "supply_chain.purchasing.order.create_from_request".into(),
        input: json!({
            "company_id": 1,
            "request_id": approved_request.id,
            "supplier_id": supplier.id,
            "currency_code": "MYR",
            "lines": [{
                "description": "Override line",
                "quantity": "1",
                "unit": "visit",
                "unit_price": "10",
                "tax_code_id": tax.id
            }]
        }),
    }];
    let lines_override_preview = plans.preview(db, &browser, &from_req_with_lines).await;
    if matches!(&lines_override_preview, Ok(plan) if plan["valid"] != false)
        || plans
            .commit(db, &manager, &browser, &from_req_with_lines)
            .await
            .is_ok()
    {
        return Err("order.create_from_request accepted a lines override".into());
    }
    let from_req_ok = [PlannedOperation {
        key: "supply_chain.purchasing.order.create_from_request".into(),
        input: json!({
            "company_id": 1,
            "request_id": approved_request.id,
            "supplier_id": supplier.id,
            "currency_code": "MYR",
            "expected_on": "2026-12-15"
        }),
    }];
    let from_req_preview = preview(db, &plans, &browser, &from_req_ok).await?;
    let from_req_result = &from_req_preview["results"][0]["preview"]["result"];
    if from_req_preview["valid"] != true
        || from_req_result["expected_on"] != "2026-12-15"
        || from_req_result["lines"][0]["description"] != "Forklift annual service"
    {
        return Err(format!("order.create_from_request preview failed: {from_req_preview}").into());
    }
    let from_req_committed = plans.commit(db, &manager, &browser, &from_req_ok).await?;
    let from_req_record = &from_req_committed["results"][0]["result"]["result"]["record"];
    if from_req_record["purchase_request_id"] != approved_request.id
        || from_req_record["expected_on"] != "2026-12-15"
        || from_req_record["lines"][0]["description"] != "Forklift annual service"
    {
        return Err(format!("order.create_from_request returned {from_req_record}").into());
    }

    let ops = [operation(1, "2.5", "Permission check")];
    let _review = preview(db, &plans, &browser, &ops).await?;
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            MANAGE_ORDERS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    println!(
        "H7 permission revoked after preview: {:?}",
        plans.commit(db, &manager, &browser, &ops).await
    );
    grants
        .set_direct(db, admin, manager.user(), MANAGE_ORDERS, None)
        .await?;
    for mut op in [
        operation(1, "0", "Invalid quantity"),
        operation(1, "1.23456", "Invalid scale"),
    ] {
        op.input["reason"] = json!("");
        preview(db, &plans, &browser, &[op]).await?;
    }
    let mut empty = operation(1, "2.5", "No lines");
    empty.input["lines"] = json!([]);
    preview(db, &plans, &browser, &[empty]).await?;

    let ops = [operation(1, "3.5", "Changed quantity")];
    let _review = preview(db, &plans, &browser, &ops).await?;
    println!(
        "H7 changed-line commit: {:?}",
        plans.commit(db, &manager, &browser, &ops).await?
    );
    let own_vote = crate::order_review::vote(db, services, &manager, 1, draft.id, true, "").await;
    if own_vote.is_ok() {
        return Err("preparer unexpectedly approved their own amendment".into());
    }
    println!("H7 own approval refused: {own_vote:?}");
    crate::order_review::vote(db, services, admin, 1, draft.id, true, "Reapproved").await?;
    crate::order_review::withdraw_rule(db, services, admin, 1).await?;
    let send = send_order(db).await?;
    let sent = plans.submit(db, &manager, &browser, &send).await?;
    if sent["result"]["record"]["status"] != "sent" {
        return Err(format!("reviewed send did not mark the order sent: {sent}").into());
    }
    let ops = [operation(2, "3.5000", "Sent order header")];
    let _review = preview(db, &plans, &browser, &ops).await?;
    println!(
        "H7 sent header-only commit: {:?}",
        plans.commit(db, &manager, &browser, &ops).await?
    );
    let detail = registry
        .read(
            db,
            &manager,
            "supply_chain.purchasing.order.get",
            &json!({"company_id": 1, "order_id": draft.id}),
        )
        .await?;
    let detail_record = &detail["result"]["record"];
    if detail_record["lines"][0]["requested_on"] != "2026-12-04"
        || detail_record["amendments"][0]["lines"][0]["confirmed_on"] != "2026-12-06"
        || detail_record["id"] != draft.id
        || detail_record["events"]
            .as_array()
            .is_none_or(|e| e.is_empty())
        || detail_record["amendment_count"] != 3
        || detail_record["amendments"]
            .as_array()
            .is_none_or(|a| a.len() != 3)
        || detail_record["revision"].as_str().is_none()
    {
        return Err(format!("order.get missed history or amendments: {detail}").into());
    }
    // Uncommittable preview must fail before commit: tolerance > 100 and stale cancel revision.
    let bad_tolerance = preview(
        db,
        &plans,
        &browser,
        &[PlannedOperation {
            key: "supply_chain.receiving.configure".into(),
            input: json!({"company_id": 1, "over_receipt_tolerance_percent": "110"}),
        }],
    )
    .await?;
    if bad_tolerance["valid"] != false {
        return Err(format!("uncommittable tolerance preview succeeded: {bad_tolerance}").into());
    }
    let stale_cancel = [PlannedOperation {
        key: "supply_chain.purchasing.order.cancel".into(),
        input: json!({
            "company_id": 1,
            "order_id": draft.id,
            "expected_revision": "stale-revision",
            "reason": "Stale check"
        }),
    }];
    let stale_cancel_preview = preview(db, &plans, &browser, &stale_cancel).await?;
    if stale_cancel_preview["valid"] != false
        || plans
            .commit(db, &manager, &browser, &stale_cancel)
            .await
            .is_ok()
    {
        return Err("stale cancel revision was accepted".into());
    }
    state(db, draft.id).await?;
    receive_only_reversal(
        db,
        services,
        purchasing,
        admin,
        &plans,
        &grants,
        &browser,
        &manager,
        supplier.id,
    )
    .await?;
    accounts.logout(db, &login.token, &login.csrf).await?;
    println!("H7 walkthrough complete; credentials removed, disposable evidence retained.");
    Ok(())
}
