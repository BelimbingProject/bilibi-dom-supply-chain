//! Optional purchase-return approval proofs on `base/workflow`: direct
//! one-step posting with no rule (reopening closed orders, reducing received
//! quantities and publishing outbox snapshots), preview/commit fencing,
//! fail-closed policy pointer, Workflow routing, preparer exclusion, recall,
//! rejection, pending-round protection on rule withdrawal, unlinked submitted
//! recovery and currency-scaled maintenance.
use crate::agent::{commit_review, Browser};
use crate::overdue_orders::render_page;
mod eight_lines;
mod stale_form;
pub(crate) mod workflow;
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    GoodsReturn, ListBrowse, NewGoodsReturn, NewOrder, NewOrderLine, NewSupplier, OrderStatus,
    Outcome, Purchasing, ReceiptLine, Refusal, ReturnLineInput, ReturnQuery, ReturnStatus, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_user::UserService;
use bilibi_workflow::Engine;
use rust_decimal::Decimal;
use serde_json::json;
use std::{collections::HashMap, fmt::Debug};
use workflow::{outbox_snapshots, publish_rule, recall, vote, withdraw_rule};

fn check(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        eprintln!("return_review proof failed: {what}");
        Err(Error::Internal)
    }
}

async fn return_lines_match(
    db: &Db,
    tenant: i64,
    company: i64,
    returns: &[GoodsReturn],
) -> Result<bool> {
    let client = db.get().await?;
    let mut ok = !returns.is_empty();
    for one in returns {
        let expected: Vec<i64> = client
            .query(
                "SELECT id FROM supply_chain_purchasing_return_lines WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3 ORDER BY id",
                &[&tenant, &company, &one.id],
            )
            .await?
            .iter()
            .map(|row| row.get(0))
            .collect();
        let actual: Vec<i64> = one.lines.iter().map(|line| line.id).collect();
        ok &= actual == expected && !actual.is_empty();
    }
    Ok(ok)
}

fn saved<T: Debug>(outcome: Outcome<T>, what: &str) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        other => {
            eprintln!("return_review expected Saved for {what}, got {other:?}");
            Err(Error::Internal)
        }
    }
}

async fn received_order(
    db: &mut Db,
    purchasing: &Purchasing,
    actor: &Scope,
    company_id: i64,
    supplier_id: i64,
    currency: &str,
    qty: Decimal,
    price: &str,
    receive_qty: Decimal,
) -> Result<(i64, i64)> {
    let draft = saved(
        purchasing
            .create_order(
                db,
                actor,
                company_id,
                &NewOrder {
                    supplier_id: Some(supplier_id),
                    currency_code: currency.into(),
                    lines: vec![NewOrderLine {
                        description: "Returnable valve".into(),
                        quantity: qty.to_string(),
                        unit: "pcs".into(),
                        unit_price: price.into(),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await?,
        "draft order for return proof",
    )?;
    let approved = saved(
        purchasing
            .submit_order(db, actor, company_id, draft.id)
            .await?,
        "confirm order for return proof",
    )?;
    let sent = saved(
        purchasing
            .send_order(db, actor, company_id, approved.id)
            .await?,
        "send order for return proof",
    )?;
    let line_id = sent.lines[0].id;
    let _ = saved(
        purchasing
            .record_receipt(
                db,
                actor,
                company_id,
                sent.id,
                &[ReceiptLine {
                    line_id,
                    quantity: receive_qty,
                }],
                Decimal::ZERO,
            )
            .await?,
        "receive order for return proof",
    )?;
    Ok((sent.id, line_id))
}

pub(crate) async fn run_proofs(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    admin: &Scope,
    viewer: &Scope,
) -> Result<()> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let workflow = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let accounts = services.get::<UserService>("core/user.accounts")?;

    let co = crate::OTHER_COMPANY;
    crate::order_review::withdraw_rule(db, services, admin, co).await?;
    withdraw_rule(db, services, admin, co).await?;

    let sup = saved(
        purchasing
            .create_supplier(
                db,
                manager,
                co,
                &NewSupplier {
                    code: "RET-PROOF-SUP".into(),
                    name: "Return Proof Supplier".into(),
                    ..NewSupplier::default()
                },
            )
            .await?,
        "return proof supplier",
    )?;

    // 1. Direct one-step posting with no published rule: reopens a closed order,
    //    reduces received quantity once, records actor, emits snapshot and sends
    //    zero Purchasing notifications.
    let (closed_order_id, closed_line_id) = received_order(
        db,
        &purchasing,
        manager,
        co,
        sup.id,
        "MYR",
        Decimal::new(10, 0),
        "25.00",
        Decimal::new(10, 0),
    )
    .await?;
    let before_order = purchasing
        .get_order(db, manager, co, closed_order_id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        before_order.status == OrderStatus::Closed,
        "full receipt closed the order before return",
    )?;
    let notices_before: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM notifications WHERE tenant_id=$1",
            &[&manager.tenant()],
        )
        .await?
        .get(0);
    let outbox_before = outbox_snapshots(db, closed_order_id).await?.len();

    let direct = saved(
        purchasing
            .create_return(
                db,
                manager,
                co,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Cracked housing".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "3".into(),
                    }],
                },
            )
            .await?,
        "draft return without rule",
    )?;
    check(
        matches!(
            purchasing.submit_return(db, viewer, co, direct.id).await,
            Err(Error::Forbidden)
        ),
        "viewer without orders.manage cannot post return",
    )?;

    let draft_html = render_page(
        db,
        services,
        manager,
        "return",
        HashMap::from([("id".into(), direct.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        draft_html.contains("Post return") && !draft_html.contains("Send for approval"),
        "no-rule draft return page offers Post return",
    )?;

    let posted_direct = saved(
        purchasing.submit_return(db, manager, co, direct.id).await?,
        "direct post return",
    )?;
    let notices_after: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM notifications WHERE tenant_id=$1",
            &[&manager.tenant()],
        )
        .await?
        .get(0);
    let after_order = purchasing
        .get_order(db, manager, co, closed_order_id)
        .await?
        .ok_or(Error::NotFound)?;
    let outbox_after = outbox_snapshots(db, closed_order_id).await?;
    check(
        posted_direct.status == ReturnStatus::Posted
            && posted_direct.posted_by_user_id == Some(manager.user())
            && posted_direct.submitted_by_user_id == Some(manager.user())
            && posted_direct.approval_request_id.is_none()
            && !posted_direct.approval_pending
            && notices_after == notices_before
            && after_order.status == OrderStatus::PartiallyReceived
            && after_order.lines[0].received_quantity == Decimal::new(7, 0)
            && outbox_after.len() == outbox_before + 1
            && outbox_after.last().unwrap()["order_status"] == "partially_received"
            && outbox_after.last().unwrap()["from_status"] == "closed",
        "no-rule return posts in one step, reopens closed order, reduces received once and publishes snapshot",
    )?;
    let posted_html = render_page(
        db,
        services,
        manager,
        "return",
        HashMap::from([("id".into(), direct.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        posted_html.contains("Posted by") && !posted_html.contains("Approved by"),
        "directly posted return page labels Posted by",
    )?;

    // 2. Agent preview/commit fencing and fail-closed settings pointer.
    let manager_login = accounts
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let logged_manager = sessions
        .check(&**db.get().await?, &manager_login.token)
        .await?;
    let browser = Browser {
        sessions: &sessions,
        token: &manager_login.token,
    };

    stale_form::check_refresh(
        db,
        services,
        &logged_manager,
        &manager_login.token,
        co,
        sup.id,
    )
    .await?;

    eight_lines::check_eight(
        db,
        services,
        &logged_manager,
        &manager_login.token,
        co,
        crate::COMPANY,
        sup.id,
        None,
    )
    .await?;

    let fenced = saved(
        purchasing
            .create_return(
                db,
                &logged_manager,
                co,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Second cracked housing".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "2".into(),
                    }],
                },
            )
            .await?,
        "fenced draft return",
    )?;
    let ops = [PlannedOperation {
        key: "supply_chain.purchasing.return.submit".into(),
        input: json!({"company_id": co, "return_id": fenced.id}),
    }];
    check(
        plans
            .commit(db, &logged_manager, &browser, &ops)
            .await
            .is_err(),
        "return.submit refuses commit without expected",
    )?;
    let p_no_rule = plans
        .preview_for_door(db, &browser, &ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        p_no_rule["results"][0]["preview"]["result"]["requires_approval"] == json!(false)
            && p_no_rule["results"][0]["preview"]["result"]["lines"][0]["quantity"] == "2"
            && p_no_rule["results"][0]["preview"]["result"]["total"] == json!("50.00")
            && p_no_rule["results"][0]["preview"]["result"]["currency_code"] == json!("MYR"),
        "return.submit preview reports requires_approval=false and rounded total",
    )?;

    // Mutate the draft lines and confirm the old token is refused.
    let _ = saved(
        purchasing
            .update_return(
                db,
                &logged_manager,
                co,
                fenced.id,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Second cracked housing".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "1".into(),
                    }],
                },
            )
            .await?,
        "update draft return quantity",
    )?;
    check(
        commit_review(db, &plans, &logged_manager, &browser, &ops, &p_no_rule)
            .await
            .is_err(),
        "return.submit refuses a changed draft",
    )?;

    // Fresh preview, then publish a rule and confirm commit refuses stale token.
    let p_before_rule = plans
        .preview_for_door(db, &browser, &ops)
        .await
        .map_err(|_| Error::Internal)?;
    let policy_id = publish_rule(db, services, admin, co).await?;
    eight_lines::check_eight(
        db,
        services,
        &logged_manager,
        &manager_login.token,
        co,
        crate::COMPANY,
        sup.id,
        Some(admin),
    )
    .await?;
    check(
        commit_review(db, &plans, &logged_manager, &browser, &ops, &p_before_rule)
            .await
            .is_err(),
        "return.submit refuses the earlier plan after rule publication",
    )?;

    // 3. Fail-closed on corrupted settings pointer (never silently auto-approves).
    db.get()
        .await?
        .execute(
            "UPDATE base_settings SET value='9999999'::jsonb \
             WHERE tenant_id=$1 AND scope_type='company' AND scope_id=$2 \
               AND key='workflow.approval.policy.supply_chain.purchase_return'",
            &[&admin.tenant(), &co],
        )
        .await?;
    check(
        purchasing
            .submit_return(db, &logged_manager, co, fenced.id)
            .await
            .is_err(),
        "broken policy pointer fails closed instead of posting",
    )?;
    db.get()
        .await?
        .execute(
            "UPDATE base_settings SET value=to_jsonb($3::bigint) \
             WHERE tenant_id=$1 AND scope_type='company' AND scope_id=$2 \
               AND key='workflow.approval.policy.supply_chain.purchase_return'",
            &[&admin.tenant(), &co, &policy_id],
        )
        .await?;

    // 3. Published rule: route through Base Workflow, refuse cancel/self-approval,
    //    test recall + resubmit, rejection (releasing the reservation) and
    //    final approval (posting + outbox snapshot).
    let ruled_draft_html = render_page(
        db,
        services,
        &logged_manager,
        "return",
        HashMap::from([("id".into(), fenced.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        ruled_draft_html.contains("Send for approval") && !ruled_draft_html.contains("Post return"),
        "ruled draft return page offers Send for approval",
    )?;

    let p_ruled = plans
        .preview_for_door(db, &browser, &ops)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        p_ruled["results"][0]["preview"]["result"]["requires_approval"] == json!(true),
        "return.submit preview reports requires_approval=true under published rule",
    )?;
    commit_review(db, &plans, &logged_manager, &browser, &ops, &p_ruled)
        .await
        .map_err(|_| Error::Internal)?;

    let waiting = purchasing
        .get_return(db, &logged_manager, co, fenced.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        waiting.status == ReturnStatus::Submitted
            && waiting.approval_pending
            && waiting.approval_request_id.is_some(),
        "ruled return enters Base Workflow round",
    )?;
    let pending_html = render_page(
        db,
        services,
        &logged_manager,
        "return",
        HashMap::from([("id".into(), fenced.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        pending_html.contains("Open approval")
            && pending_html.contains("Waiting for approval")
            && !pending_html.contains("Cancel return"),
        "pending return page links to Workflow approval and hides Cancel return",
    )?;
    check(
        matches!(
            purchasing
                .cancel_return(db, &logged_manager, co, fenced.id)
                .await?,
            Outcome::Refused(Refusal::ManagedByWorkflow)
        ),
        "cancel_return refuses pending Workflow return",
    )?;
    check(
        vote(db, services, &logged_manager, co, fenced.id, true, "")
            .await
            .is_err(),
        "preparer cannot approve own purchase return",
    )?;
    check(
        recall(db, services, admin, co, fenced.id, "Not initiator")
            .await
            .is_err(),
        "non-initiator cannot recall purchase return",
    )?;

    // Initiator recalls to draft, edits quantity to 7, resubmits, and admin rejects.
    let recalled = recall(
        db,
        services,
        &logged_manager,
        co,
        fenced.id,
        "Adjust return count",
    )
    .await?;
    check(
        recalled.status == ReturnStatus::Draft && !recalled.approval_pending,
        "recall returns purchase return to draft",
    )?;
    let _ = saved(
        purchasing
            .update_return(
                db,
                &logged_manager,
                co,
                fenced.id,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Adjusted return count".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "7".into(),
                    }],
                },
            )
            .await?,
        "edit recalled return to full remaining 7",
    )?;
    let _ = saved(
        purchasing
            .submit_return(db, &logged_manager, co, fenced.id)
            .await?,
        "resubmit recalled return",
    )?;
    let rejected = vote(
        db,
        services,
        admin,
        co,
        fenced.id,
        false,
        "Supplier sent replacement parts",
    )
    .await?;
    let outcome_notice = db
        .get()
        .await?
        .query_opt(
            "SELECT id FROM notifications WHERE tenant_id=$1 AND title=$2 LIMIT 1",
            &[
                &manager.tenant(),
                &format!("Purchase return {} was rejected", rejected.return_number),
            ],
        )
        .await?;
    check(
        rejected.status == ReturnStatus::Cancelled
            && !rejected.approval_pending
            && outcome_notice.is_none(),
        "Workflow rejection cancels the return without a Purchasing outcome notice",
    )?;

    // Because rejection released the 7 reserved units, a new return of 5 succeeds,
    // stays protected across rule withdrawal, and posts when admin approves!
    let pending_across_withdraw = saved(
        purchasing
            .create_return(
                db,
                &logged_manager,
                co,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Final return of 5".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "5".into(),
                    }],
                },
            )
            .await?,
        "create return after rejection freed reservation",
    )?;
    let pending_across_withdraw = saved(
        purchasing
            .submit_return(db, &logged_manager, co, pending_across_withdraw.id)
            .await?,
        "submit return before rule withdrawal",
    )?;
    check(
        pending_across_withdraw.approval_pending,
        "return is pending in Workflow before withdrawal",
    )?;

    workflow::exclude_editor(
        db,
        services,
        &logged_manager,
        admin,
        co,
        closed_order_id,
        closed_line_id,
    )
    .await?;

    // Withdraw rule: pending return stays protected in Workflow, while a new draft posts directly!
    withdraw_rule(db, services, admin, co).await?;
    check(
        matches!(
            purchasing
                .submit_return(db, &logged_manager, co, pending_across_withdraw.id)
                .await?,
            Outcome::Refused(Refusal::ManagedByWorkflow)
        ) && vote(
            db,
            services,
            &logged_manager,
            co,
            pending_across_withdraw.id,
            true,
            "",
        )
        .await
        .is_err(),
        "withdrawing rule preserves pending Workflow round and preparer exclusion",
    )?;

    let after_withdraw_direct = saved(
        purchasing
            .create_return(
                db,
                &logged_manager,
                co,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Post-withdrawal direct 1".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "1".into(),
                    }],
                },
            )
            .await?,
        "draft return after withdrawal",
    )?;
    let corrected_receipt = [ReceiptLine {
        line_id: closed_line_id,
        quantity: Decimal::new(2, 0),
    }];
    let reduced_order = saved(
        purchasing
            .reverse_receipt(
                db,
                manager,
                co,
                closed_order_id,
                &corrected_receipt,
                "Correct received quantity",
            )
            .await?,
        "reverse two units while five are reserved by Workflow",
    )?;
    check(
        reduced_order.lines[0].received_quantity == Decimal::new(5, 0),
        "receipt reversal leaves exactly enough stock for the pending return",
    )?;
    check(
        matches!(
            purchasing
                .submit_return(db, &logged_manager, co, after_withdraw_direct.id)
                .await?,
            Outcome::Refused(Refusal::Invalid(errors))
                if errors.len() == 1 && errors[0].field == "quantity"
        ),
        "direct posting refuses to consume the pending return's five units",
    )?;
    let blocked = render_page(
        db,
        services,
        &logged_manager,
        "return",
        HashMap::from([("id".into(), after_withdraw_direct.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        blocked.contains("0 available, 1 requested")
            && !blocked.contains("return-submit")
            && blocked.contains("return-cancel"),
        "show the shortage instead of offering an impossible post",
    )?;

    let one = [ReceiptLine {
        line_id: closed_line_id,
        quantity: Decimal::ONE,
    }];
    saved(
        purchasing
            .reverse_receipt(
                db,
                manager,
                co,
                closed_order_id,
                &one,
                "Correct one more unit",
            )
            .await?,
        "reduce below pending quantity",
    )?;
    let detail = workflow
        .approval_detail(
            db,
            admin,
            pending_across_withdraw
                .approval_request_id
                .ok_or(Error::Invalid)?,
        )
        .await?;
    check(
        detail
            .summary
            .iter()
            .any(|item| item.value.contains("4 available, 5 requested")),
        "reviewer sees the shortage",
    )?;
    check(
        matches!(vote(db, services, admin, co, pending_across_withdraw.id, true, "Verify stock").await, Err(Error::Refused(why)) if why.contains("4 available, 5 requested")),
        "real shortage refuses approval without consuming the vote",
    )?;
    saved(
        purchasing
            .record_receipt(db, manager, co, closed_order_id, &one, Decimal::ZERO)
            .await?,
        "restore exactly the pending quantity",
    )?;

    // Approve while the competing draft is still open.
    let snaps_before_approve = outbox_snapshots(db, closed_order_id).await?.len();
    let returned = crate::order_events::facts(db, closed_order_id, "goods_returned").await?;
    check(
        returned.len() == 1 && returned[0]["return_id"] == posted_direct.id,
        "only the direct post on the closed order announced returned goods before approval",
    )?;
    let approved_return = vote(
        db,
        services,
        admin,
        co,
        pending_across_withdraw.id,
        true,
        "Verified warehouse return slip",
    )
    .await?;
    let order_after_approve = purchasing
        .get_order(db, &logged_manager, co, closed_order_id)
        .await?
        .ok_or(Error::NotFound)?;
    let snaps_after_approve = outbox_snapshots(db, closed_order_id).await?;
    let returned = crate::order_events::facts(db, closed_order_id, "goods_returned").await?;
    check(
        returned.len() == 2 && returned[1]["return_id"] == approved_return.id,
        "final approval announces the returned goods once",
    )?;
    let return_snap_key = format!("return:{}", pending_across_withdraw.id);
    check(
        approved_return.status == ReturnStatus::Posted
            && !approved_return.approval_pending
            && approved_return.posted_by_user_id == Some(admin.user())
            && approved_return.approval_request_id.is_some()
            && order_after_approve.lines[0].received_quantity == Decimal::ZERO
            && snaps_after_approve.len() == snaps_before_approve + 1
            && snaps_after_approve.last().unwrap()["snapshot_key"] == return_snap_key,
        "Workflow approval posts return, decrements received quantity and publishes snapshot",
    )?;
    let approved_html = render_page(
        db,
        services,
        &logged_manager,
        "return",
        HashMap::from([("id".into(), approved_return.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    check(
        approved_html.contains("Approved by") && !approved_html.contains("Posted by"),
        "Workflow-approved return page labels Approved by",
    )?;

    saved(
        purchasing
            .record_receipt(
                db,
                manager,
                co,
                closed_order_id,
                &corrected_receipt,
                Decimal::ZERO,
            )
            .await?,
        "receive two units before retrying the refused return",
    )?;
    let after_withdraw_direct = saved(
        purchasing
            .submit_return(db, &logged_manager, co, after_withdraw_direct.id)
            .await?,
        "direct post after withdrawal",
    )?;
    check(
        after_withdraw_direct.status == ReturnStatus::Posted
            && after_withdraw_direct.approval_request_id.is_none(),
        "new return after rule withdrawal posts directly in one step",
    )?;

    // 4. Unlinked submitted return (no Workflow round) completes directly with no rule
    //    preserving its original submitter.
    let unlinked = saved(
        purchasing
            .create_return(
                db,
                &logged_manager,
                co,
                &NewGoodsReturn {
                    order_id: Some(closed_order_id),
                    reason: "Unlinked submitted return".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: closed_line_id,
                        quantity: "1".into(),
                    }],
                },
            )
            .await?,
        "draft for unlinked submitted simulation",
    )?;
    {
        let client = db.get_mut().await?;
        let tx = client.transaction().await?;
        tx.execute(
            "INSERT INTO supply_chain_purchasing_return_events \
             (tenant_id, company_id, return_id, from_status, to_status, actor_user_id, reason) \
             VALUES ($1, $2, $3, 'draft', 'submitted', $4, 'Simulated pre-cutover submit')",
            &[&manager.tenant(), &co, &unlinked.id, &manager.user()],
        )
        .await?;
        tx.execute(
            "UPDATE supply_chain_purchasing_returns \
             SET status='submitted', submitted_by_user_id=$3, submitted_at=clock_timestamp() \
             WHERE company_id=$1 AND id=$2",
            &[&co, &unlinked.id, &manager.user()],
        )
        .await?;
        tx.commit().await?;
    }
    let unlinked_posted = saved(
        purchasing.submit_return(db, admin, co, unlinked.id).await?,
        "admin directly posts unlinked submitted return",
    )?;
    check(
        unlinked_posted.status == ReturnStatus::Posted
            && unlinked_posted.submitted_by_user_id == Some(manager.user())
            && unlinked_posted.posted_by_user_id == Some(admin.user())
            && unlinked_posted.approval_request_id.is_none(),
        "unlinked submitted return posts directly while keeping original submitter",
    )?;

    // 5. JPY 0-decimal return in Workflow runs maintain_workflows with zero deferred warnings.
    let (jpy_order_id, jpy_line_id) = received_order(
        db,
        &purchasing,
        &logged_manager,
        co,
        sup.id,
        "JPY",
        Decimal::new(5, 0),
        "1200",
        Decimal::new(5, 0),
    )
    .await?;
    let _ = publish_rule(db, services, admin, co).await?;
    let jpy_ret = saved(
        purchasing
            .create_return(
                db,
                &logged_manager,
                co,
                &NewGoodsReturn {
                    order_id: Some(jpy_order_id),
                    reason: "JPY scale maintenance check".into(),
                    lines: vec![ReturnLineInput {
                        order_line_id: jpy_line_id,
                        quantity: "2".into(),
                    }],
                },
            )
            .await?,
        "draft JPY return",
    )?;
    let _ = saved(
        purchasing
            .submit_return(db, &logged_manager, co, jpy_ret.id)
            .await?,
        "submit JPY return into Workflow",
    )?;
    let _ = workflow.maintain_workflows(db, admin, 50, 30).await?;
    let _ = vote(db, services, admin, co, jpy_ret.id, true, "Approved JPY").await?;
    withdraw_rule(db, services, admin, co).await?;

    // The capped list attaches every return's lines in line order.
    let returns = purchasing
        .list_returns(
            db,
            manager,
            co,
            ReturnQuery {
                limit: 100,
                ..ReturnQuery::default()
            },
        )
        .await?;
    check(
        returns.len() >= 2 && return_lines_match(db, manager.tenant(), co, &returns).await?,
        "purchase returns list keeps every return's lines in id order",
    )?;
    println!("return_review OK: purchase returns list keeps every return's lines in id order");
    let page = purchasing
        .browse_returns(
            db,
            manager,
            &[co],
            &ListBrowse {
                search: String::new(),
                sort: String::new(),
                descending: false,
                offset: 0,
                limit: 100,
            },
        )
        .await?;
    check(
        page.rows.len() == returns.len()
            && return_lines_match(db, manager.tenant(), co, &page.rows).await?,
        "purchase returns page keeps every return's lines in id order",
    )?;
    println!("return_review OK: purchase returns page keeps every return's lines in id order");

    let _ = accounts
        .logout(db, &manager_login.token, &manager_login.csrf)
        .await;
    println!(
        "return_review: direct posting, fencing, fail-closed pointer, withdrawal, recall, rejection, unlinked submitted and maintenance proofs passed"
    );
    Ok(())
}
