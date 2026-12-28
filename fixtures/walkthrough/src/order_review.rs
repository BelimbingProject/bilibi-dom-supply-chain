//! Shared Workflow helpers and direct-vs-ruled proofs for purchase orders.
use crate::agent::Browser;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlannedOperation, Plans},
};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    default_order_approval_rules, NewOpeningOrder, NewOrder, NewOrderLine, NewSupplier, Order,
    OrderAmendment, OrderStatus, Outcome, Purchasing, Refusal, ORDER_APPROVAL_CASE,
    ORDER_APPROVAL_DECIDE, ORDER_APPROVAL_POLICY_CONTRACT, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_user::UserService;
use bilibi_workflow::{ActionRequest, ApprovalPolicyChange, ApprovalStage, Engine};
use serde_json::json;

pub(crate) async fn publish_rule(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
) -> Result<i64> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let current = match engine
        .approval_policy(db, actor, ORDER_APPROVAL_CASE, company)
        .await
    {
        Ok((id, _)) => (id != 0).then_some(id),
        Err(Error::NotFound) => None,
        Err(e) => return Err(e),
    };
    let c = db.get_mut().await?;
    let mut tx = mutations
        .begin(c, actor.mutation_context(ORDER_APPROVAL_POLICY_CONTRACT))
        .await?;
    let id = engine
        .publish_approval_policy_in(
            &mut tx,
            actor,
            ApprovalPolicyChange {
                case: ORDER_APPROVAL_CASE,
                company,
                expected: current,
                policy: default_order_approval_rules(),
                reason: "Require independent purchase order review",
            },
        )
        .await?;
    tx.commit().await?;
    Ok(id)
}

pub(crate) async fn withdraw_rule(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
) -> Result<()> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let current = match engine
        .approval_policy(db, actor, ORDER_APPROVAL_CASE, company)
        .await
    {
        Ok((id, _)) if id != 0 => id,
        Ok(_) | Err(Error::NotFound) => return Ok(()),
        Err(e) => return Err(e),
    };
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let accounts = services.get::<UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let login = accounts
        .login(
            db,
            "admin@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let logged_admin = sessions.check(&**db.get().await?, &login.token).await?;
    let submitted = contracts
        .submit(
            db,
            &Call {
                scope: &logged_admin,
                credential: &login.token,
                service: "base/workflow.approval-pages",
                event: "approval.supply_chain.purchasing.order.approval.rules",
                contract: ORDER_APPROVAL_POLICY_CONTRACT,
            },
            json!({
                "company": company,
                "expected": current,
                "withdraw": true,
                "reason": "New purchase orders no longer require approval",
            }),
        )
        .await
        .map_err(|_| Error::Internal);
    let _ = accounts.logout(db, &login.token, &login.csrf).await;
    submitted.map(|_| ())
}

pub(crate) async fn vote(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
    order_id: i64,
    approve: bool,
    reason: &str,
) -> Result<Order> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let row = db
        .get()
        .await?
        .query_opt(
            "SELECT r.id,r.version,r.routing_version,r.stage_index,r.stages,o.version \
             FROM supply_chain_purchasing_orders o \
             JOIN base_workflow_approval_requests r \
               ON r.tenant_id=o.tenant_id AND r.id=o.approval_request_id \
             WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=$3 AND r.case_key=$4",
            &[&actor.tenant(), &company, &order_id, &ORDER_APPROVAL_CASE],
        )
        .await?
        .ok_or(Error::NotFound)?;
    let request: i64 = row.get(0);
    let version: i64 = row.get(1);
    let routing_version: i64 = row.get(2);
    let stage_index: i32 = row.get(3);
    let stages: Vec<ApprovalStage> =
        serde_json::from_value(row.get(4)).map_err(|_| Error::Internal)?;
    let subject_version: i64 = row.get(5);
    let stage = stages
        .get(usize::try_from(stage_index).unwrap_or(0))
        .ok_or(Error::Conflict)?;
    let seat = stage.seats.first().ok_or(Error::Conflict)?;
    let mut action = ActionRequest::new(
        ORDER_APPROVAL_DECIDE,
        format!(
            "po-vote:{request}:{version}:{}:{approve}:{reason}",
            actor.user()
        ),
        subject_version,
    );
    action.payload = json!({
        "request": request,
        "stage": stage.key,
        "seat": seat.key,
        "version": version,
        "routing_version": routing_version,
        "approve": approve,
        "reason": reason,
        "input": {},
    });
    engine
        .execute_action(db, actor, ORDER_APPROVAL_CASE, order_id, action)
        .await?;
    purchasing
        .get_order(db, actor, company, order_id)
        .await?
        .ok_or(Error::NotFound)
}

pub(crate) async fn recall(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
    order_id: i64,
    reason: &str,
) -> Result<Order> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let current = purchasing
        .get_order(db, actor, company, order_id)
        .await?
        .ok_or(Error::NotFound)?;
    let request = current.approval_request_id.ok_or(Error::NotFound)?;
    let history = engine.approval_history(db, actor, request, 0, 1).await?;
    let c = db.get_mut().await?;
    let mut tx = mutations
        .begin(
            c,
            actor.mutation_context(bilibi_supply_chain_purchasing::ORDER_APPROVAL_RECALL_CONTRACT),
        )
        .await?;
    engine
        .recall_approval_in(&mut tx, actor, request, history.request.version, reason)
        .await?;
    tx.commit().await?;
    purchasing
        .get_order(db, actor, company, order_id)
        .await?
        .ok_or(Error::NotFound)
}

/// Same selection as migration 016: a non-opening order that was submitted,
/// approved or amended, including one later returned to draft or cancelled.
const UPGRADE_PRIOR: &str = "NOT o.opening AND o.company_id > 0 AND (\
o.status = 'submitted' OR o.submitted_by_user_id IS NOT NULL \
OR o.approved_by_user_id IS NOT NULL OR o.amendment_count > 0 OR EXISTS (\
SELECT 1 FROM supply_chain_purchasing_order_events e \
WHERE e.order_id = o.id AND e.to_status IN ('submitted', 'approved')))";

async fn upgrade_selects(db: &mut Db, tenant: i64, company: i64, order: i64) -> Result<bool> {
    Ok(db
        .get()
        .await?
        .query_one(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM supply_chain_purchasing_orders o \
                 WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=$3 AND {UPGRADE_PRIOR})"
            ),
            &[&tenant, &company, &order],
        )
        .await?
        .get(0))
}

async fn company_needs_upgrade(db: &mut Db, tenant: i64, company: i64) -> Result<bool> {
    Ok(db
        .get()
        .await?
        .query_one(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM supply_chain_purchasing_orders o \
                 WHERE o.tenant_id=$1 AND o.company_id=$2 AND {UPGRADE_PRIOR})"
            ),
            &[&tenant, &company],
        )
        .await?
        .get(0))
}

async fn install_upgrade_rule(db: &mut Db, tenant: i64, company: i64) -> Result<()> {
    db.get()
        .await?
        .query_one(
            &format!(
                "SELECT base_workflow_install_approval_policy(tenant_id,company_id,\
                 'supply_chain.purchase_order','supply-chain.purchasing.orders.approve',\
                 'Preserve purchase order approval on upgrade',false) \
                 FROM (SELECT DISTINCT o.tenant_id, o.company_id \
                       FROM supply_chain_purchasing_orders o \
                       WHERE o.tenant_id=$1 AND o.company_id=$2 AND {UPGRADE_PRIOR}) AS prior"
            ),
            &[&tenant, &company],
        )
        .await?;
    Ok(())
}

fn check(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        eprintln!("order_review proof failed: {what}");
        Err(Error::Internal)
    }
}

fn saved<T: std::fmt::Debug>(outcome: Outcome<T>, what: &str) -> Result<T> {
    match outcome {
        Outcome::Saved(v) => Ok(v),
        other => {
            eprintln!("order_review expected Saved for {what}, got {other:?}");
            Err(Error::Internal)
        }
    }
}

pub(crate) async fn run_proofs(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    admin: &Scope,
    viewer: &Scope,
) -> Result<()> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let accounts = services.get::<UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;

    // Ensure Company 1 starts with no purchase-order rule.
    withdraw_rule(db, services, admin, crate::COMPANY).await?;

    let sup = saved(
        purchasing
            .create_supplier(
                db,
                manager,
                crate::COMPANY,
                &NewSupplier {
                    code: "DIRECT-PO".into(),
                    name: "Direct Confirmation Supplies".into(),
                    ..NewSupplier::default()
                },
            )
            .await?,
        "create direct supplier",
    )?;
    let mk_line = |qty: &str, price: &str| NewOrderLine {
        description: "Shop Towel Roll".into(),
        external_item_ref: "TOWEL-1".into(),
        quantity: qty.into(),
        unit: "roll".into(),
        unit_price: price.into(),
        ..NewOrderLine::default()
    };

    // 1. Direct confirmation (no rule): one buyer completes in one step,
    // recorded under their account with approved_by_user_id left None.
    let direct_draft = saved(
        purchasing
            .create_order(
                db,
                manager,
                crate::COMPANY,
                &NewOrder {
                    supplier_id: Some(sup.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("4", "12.50")],
                    ..NewOrder::default()
                },
            )
            .await?,
        "create direct draft",
    )?;
    let confirmed = saved(
        purchasing
            .submit_order(db, manager, crate::COMPANY, direct_draft.id)
            .await?,
        "direct confirm",
    )?;
    check(
        confirmed.status == OrderStatus::Approved
            && confirmed.submitted_by_user_id == Some(manager.user())
            && confirmed.approved_by_user_id.is_none()
            && confirmed.approved_at.is_none()
            && !confirmed.approval_pending
            && confirmed.approval_request_id.is_none(),
        "no-rule submit confirms directly to approved without a fictional second approver",
    )?;

    // Changed-line amendment on an Approved order with no rule confirms the
    // new revision directly to Approved and emits one new order_approved event
    // without a false order_status_changed.
    let approved_events_before: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND subject=$2 AND name='supply_chain/purchasing.order_approved'",
            &[&manager.tenant(), &format!("order:{}", confirmed.id)],
        )
        .await?
        .get(0);
    let status_events_before: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND subject=$2 AND name='supply_chain/purchasing.order_status_changed'",
            &[&manager.tenant(), &format!("order:{}", confirmed.id)],
        )
        .await?
        .get(0);
    let reconfirmed = saved(
        purchasing
            .amend_order(
                db,
                manager,
                crate::COMPANY,
                confirmed.id,
                &OrderAmendment {
                    reason: "Add two rolls".into(),
                    lines: vec![mk_line("6", "12.50")],
                    ..OrderAmendment::default()
                },
            )
            .await?,
        "direct changed-line amendment on approved",
    )?;
    let approved_events_after: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND subject=$2 AND name='supply_chain/purchasing.order_approved'",
            &[&manager.tenant(), &format!("order:{}", confirmed.id)],
        )
        .await?
        .get(0);
    let status_events_after: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND subject=$2 AND name='supply_chain/purchasing.order_status_changed'",
            &[&manager.tenant(), &format!("order:{}", confirmed.id)],
        )
        .await?
        .get(0);
    check(
        reconfirmed.status == OrderStatus::Approved
            && reconfirmed.amendment_count == 1
            && reconfirmed.version == confirmed.version + 1
            && reconfirmed.approved_by_user_id.is_none()
            && approved_events_after == approved_events_before + 2
            && status_events_after == status_events_before,
        "direct changed-line amendment on approved emits order_approved for retained generations without spurious status_changed",
    )?;

    // Marking sent remains separate, and changing lines on a Sent order with no
    // rule moves Sent -> Approved (clearing sent_at so outward send stays explicit).
    let sent = saved(
        purchasing
            .send_order(db, manager, crate::COMPANY, confirmed.id)
            .await?,
        "mark direct order sent",
    )?;
    check(sent.sent_at.is_some(), "send_order sets sent_at")?;
    let unsent = saved(
        purchasing
            .amend_order(
                db,
                manager,
                crate::COMPANY,
                confirmed.id,
                &OrderAmendment {
                    reason: "Adjust price before dispatch".into(),
                    lines: vec![mk_line("6", "12.00")],
                    ..OrderAmendment::default()
                },
            )
            .await?,
        "direct changed-line amendment on sent",
    )?;
    check(
        unsent.status == OrderStatus::Approved && unsent.sent_at.is_none(),
        "direct changed-line amendment on sent clears sent_at and keeps marking sent separate",
    )?;

    // 2. AI Connect preview/commit fencing on order.submit + rule change invalidation.
    let login = accounts
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let logged_manager = sessions.check(&**db.get().await?, &login.token).await?;
    let browser = Browser {
        sessions: &sessions,
        token: &login.token,
    };
    let agent_draft = saved(
        purchasing
            .create_order(
                db,
                &logged_manager,
                crate::COMPANY,
                &NewOrder {
                    supplier_id: Some(sup.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("2", "25.00")],
                    ..NewOrder::default()
                },
            )
            .await?,
        "create agent draft",
    )?;
    let mut submit_op = [PlannedOperation {
        key: "supply_chain.purchasing.order.submit".into(),
        input: json!({"company_id": crate::COMPANY, "order_id": agent_draft.id}),
    }];
    let preview_no_rule = plans
        .preview(db, &browser, &submit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let quoted = &preview_no_rule["results"][0]["preview"]["result"];
    check(
        preview_no_rule["valid"] == true
            && quoted["requires_approval"] == false
            && quoted["total"] == "50.00"
            && quoted["currency_code"] == "MYR"
            && quoted["expected"].is_string(),
        "order.submit preview reports requires_approval=false and exact total",
    )?;
    // Unreviewed commit (missing expected) is refused.
    check(
        plans
            .commit(db, &logged_manager, &browser, &submit_op)
            .await
            .is_err(),
        "order.submit refuses commit without expected",
    )?;
    // Publishing a rule after preview invalidates that preview's expected!
    submit_op[0].input["expected"] = quoted["expected"].clone();
    let policy_id = publish_rule(db, services, admin, crate::COMPANY).await?;
    check(
        plans
            .commit(db, &logged_manager, &browser, &submit_op)
            .await
            .is_err(),
        "publishing an approval rule invalidates a prior no-rule submit preview",
    )?;

    // 3. Fail-closed on corrupted settings pointer (never silently auto-approves!).
    db.get()
        .await?
        .execute(
            "UPDATE base_settings SET value='9999999'::jsonb \
             WHERE tenant_id=$1 AND scope_type='company' AND scope_id=$2 \
               AND key='workflow.approval.policy.supply_chain.purchase_order'",
            &[&admin.tenant(), &crate::COMPANY],
        )
        .await?;
    check(
        purchasing
            .submit_order(db, &logged_manager, crate::COMPANY, agent_draft.id)
            .await
            .is_err(),
        "broken policy pointer fails closed instead of auto-approving",
    )?;
    db.get()
        .await?
        .execute(
            "UPDATE base_settings SET value=to_jsonb($3::bigint) \
             WHERE tenant_id=$1 AND scope_type='company' AND scope_id=$2 \
               AND key='workflow.approval.policy.supply_chain.purchase_order'",
            &[&admin.tenant(), &crate::COMPANY, &policy_id],
        )
        .await?;

    // Fresh preview with published rule reports requires_approval=true and commits to Workflow.
    submit_op[0]
        .input
        .as_object_mut()
        .unwrap()
        .remove("expected");
    let preview_ruled = plans
        .preview(db, &browser, &submit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let quoted_ruled = &preview_ruled["results"][0]["preview"]["result"];
    check(
        preview_ruled["valid"] == true && quoted_ruled["requires_approval"] == true,
        "order.submit preview reports requires_approval=true under published rule",
    )?;
    submit_op[0].input["expected"] = quoted_ruled["expected"].clone();
    plans
        .commit(db, &logged_manager, &browser, &submit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let pending = purchasing
        .get_order(db, &logged_manager, crate::COMPANY, agent_draft.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        pending.status == OrderStatus::Submitted
            && pending.approval_pending
            && pending.approval_request_id.is_some(),
        "ruled order.submit opens a Workflow approval round",
    )?;

    // 4. Withdrawing the rule cannot bypass an already-waiting round.
    let admin_login = accounts
        .login(
            db,
            "admin@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let logged_admin = sessions
        .check(&**db.get().await?, &admin_login.token)
        .await?;
    contracts
        .submit(
            db,
            &Call {
                scope: &logged_admin,
                credential: &admin_login.token,
                service: "base/workflow.approval-pages",
                event: "approval.supply_chain.purchasing.order.approval.rules",
                contract: ORDER_APPROVAL_POLICY_CONTRACT,
            },
            json!({
                "company": crate::COMPANY,
                "expected": policy_id,
                "withdraw": true,
                "reason": "Future orders confirm directly",
            }),
        )
        .await
        .map_err(|_| Error::Internal)?;
    check(
        matches!(
            purchasing
                .submit_order(db, &logged_manager, crate::COMPANY, agent_draft.id)
                .await?,
            Outcome::Refused(Refusal::ManagedByWorkflow)
        ) && matches!(
            purchasing
                .cancel_order(db, &logged_admin, crate::COMPANY, agent_draft.id, "Bypass")
                .await?,
            Outcome::Refused(Refusal::ManagedByWorkflow)
        ),
        "rule withdrawal cannot bypass a pending Workflow round via submit or cancel",
    )?;
    check(
        vote(
            db,
            services,
            &logged_manager,
            crate::COMPANY,
            agent_draft.id,
            true,
            "Own order",
        )
        .await
        .is_err()
            && vote(
                db,
                services,
                viewer,
                crate::COMPANY,
                agent_draft.id,
                true,
                "No grant",
            )
            .await
            .is_err()
            && vote(
                db,
                services,
                &logged_admin,
                crate::COMPANY,
                agent_draft.id,
                false,
                "   ",
            )
            .await
            .is_err(),
        "preparer, unauthorized viewer and blank-reason rejection are refused on pending round",
    )?;
    let returned = vote(
        db,
        services,
        &logged_admin,
        crate::COMPANY,
        agent_draft.id,
        false,
        "Check pack size",
    )
    .await?;
    check(
        returned.status == OrderStatus::Draft
            && !returned.approval_pending
            && returned.version == 2,
        "rejection returns initial order to draft with incremented version",
    )?;
    // Correct the returned draft through the shared order.update operation.
    let op_registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let draft_detail = op_registry
        .read(
            db,
            &logged_manager,
            "supply_chain.purchasing.order.get",
            &json!({"company_id": crate::COMPANY, "order_id": agent_draft.id}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    let draft_rev = draft_detail["result"]["record"]["revision"]
        .as_str()
        .ok_or(Error::Internal)?
        .to_owned();
    let stale_edit = [PlannedOperation {
        key: "supply_chain.purchasing.order.update".into(),
        input: json!({
            "company_id": crate::COMPANY,
            "order_id": agent_draft.id,
            "expected_revision": "stale-revision",
            "reference": "STALE-REF",
        }),
    }];
    let stale_preview = plans
        .preview(db, &browser, &stale_edit)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        stale_preview["valid"] == false
            && plans
                .commit(db, &logged_manager, &browser, &stale_edit)
                .await
                .is_err(),
        "order.update refuses stale expected_revision on preview and commit",
    )?;
    let mut edit_op = [PlannedOperation {
        key: "supply_chain.purchasing.order.update".into(),
        input: json!({
            "company_id": crate::COMPANY,
            "order_id": agent_draft.id,
            "expected_revision": draft_rev,
            "reference": "PACK-FIXED",
            "notes": "Adjusted pack quantity",
            "lines": [{
                "description": "Shop Towel Roll",
                "external_item_ref": "TOWEL-1",
                "quantity": "3",
                "unit": "roll",
                "unit_price": "24.00",
            }],
        }),
    }];
    let edit_preview = plans
        .preview(db, &browser, &edit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let edit_quoted = &edit_preview["results"][0]["preview"]["result"];
    check(
        edit_preview["valid"] == true
            && edit_quoted["total"] == "72.00"
            && edit_quoted["pricing_revision"].is_string(),
        "order.update previews corrected draft lines and total without writing",
    )?;
    edit_op[0].input["expected_pricing"] = json!("wrong-pricing");
    check(
        plans
            .commit(db, &logged_manager, &browser, &edit_op)
            .await
            .is_err(),
        "order.update refuses commit when expected_pricing does not match",
    )?;
    edit_op[0].input["expected_pricing"] = edit_quoted["pricing_revision"].clone();
    plans
        .commit(db, &logged_manager, &browser, &edit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let edited = purchasing
        .get_order(db, &logged_manager, crate::COMPANY, agent_draft.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        edited.status == OrderStatus::Draft
            && edited.reference.as_deref() == Some("PACK-FIXED")
            && edited.notes.as_deref() == Some("Adjusted pack quantity")
            && edited.lines.len() == 1
            && edited.lines[0].quantity.normalize().to_string() == "3"
            && edited.total.to_string() == "72.00",
        "order.update saves corrected draft header and lines while keeping draft status",
    )?;
    // Now that the rule was withdrawn, resubmitting confirms directly!
    let direct_after_return = saved(
        purchasing
            .submit_order(db, &logged_manager, crate::COMPANY, agent_draft.id)
            .await?,
        "direct confirm after rule withdrawal and return",
    )?;
    check(
        direct_after_return.status == OrderStatus::Approved
            && direct_after_return.approved_by_user_id.is_none(),
        "resubmission after rule withdrawal confirms directly",
    )?;
    // Once approved, order.update must refuse edits.
    let approved_detail = op_registry
        .read(
            db,
            &logged_manager,
            "supply_chain.purchasing.order.get",
            &json!({"company_id": crate::COMPANY, "order_id": agent_draft.id}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    let approved_edit = [PlannedOperation {
        key: "supply_chain.purchasing.order.update".into(),
        input: json!({
            "company_id": crate::COMPANY,
            "order_id": agent_draft.id,
            "expected_revision": approved_detail["result"]["record"]["revision"],
            "reference": "AFTER-APPROVAL",
        }),
    }];
    let approved_preview = plans
        .preview(db, &browser, &approved_edit)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        approved_preview["valid"] == false
            && plans
                .commit(db, &logged_manager, &browser, &approved_edit)
                .await
                .is_err(),
        "order.update refuses editing a non-draft order",
    )?;

    // 5. Amended order recall/rejection & recovery without destroying the order.
    publish_rule(db, services, admin, crate::COMPANY).await?;
    let amended_pending = saved(
        purchasing
            .amend_order(
                db,
                &logged_manager,
                crate::COMPANY,
                agent_draft.id,
                &OrderAmendment {
                    reason: "Increase to 5 rolls".into(),
                    lines: vec![mk_line("5", "25.00")],
                    ..OrderAmendment::default()
                },
            )
            .await?,
        "amend into Workflow",
    )?;
    check(
        amended_pending.status == OrderStatus::Submitted && amended_pending.approval_pending,
        "changed-line amendment under rule enters Workflow",
    )?;
    let recalled = recall(
        db,
        services,
        &logged_manager,
        crate::COMPANY,
        agent_draft.id,
        "Fix price before review",
    )
    .await?;
    check(
        recalled.status == OrderStatus::Submitted
            && !recalled.approval_pending
            && recalled.amendment_count == 1,
        "recalling an amended order releases the round while keeping amendment history",
    )?;
    let reamended = saved(
        purchasing
            .amend_order(
                db,
                &logged_manager,
                crate::COMPANY,
                agent_draft.id,
                &OrderAmendment {
                    reason: "Corrected price to 24.00".into(),
                    lines: vec![mk_line("5", "24.00")],
                    ..OrderAmendment::default()
                },
            )
            .await?,
        "amend recalled amended order",
    )?;
    check(
        reamended.status == OrderStatus::Submitted
            && reamended.approval_pending
            && reamended.amendment_count == 2,
        "recalled amended order can be amended again and routed cleanly",
    )?;
    let reapproved = vote(
        db,
        services,
        &logged_admin,
        crate::COMPANY,
        agent_draft.id,
        true,
        "",
    )
    .await?;
    check(
        reapproved.status == OrderStatus::Approved
            && reapproved.approved_by_user_id == Some(logged_admin.user()),
        "independent approval without reason succeeds and stamps approved_by_user_id",
    )?;

    // Leave Company 1 with no rule for subsequent walkthrough modules.
    withdraw_rule(db, services, admin, crate::COMPANY).await?;
    // Rerunning base_workflow_install_approval_policy after withdrawal must NOT reinstate the rule!
    db.get()
        .await?
        .query_one(
            "SELECT base_workflow_install_approval_policy($1,$2,$3,'supply-chain.purchasing.orders.approve','Rerun test',false)",
            &[&admin.tenant(), &crate::COMPANY, &ORDER_APPROVAL_CASE],
        )
        .await?;
    check(
        matches!(
            engine
                .approval_policy(db, admin, ORDER_APPROVAL_CASE, crate::COMPANY)
                .await,
            Err(Error::NotFound)
        ),
        "rerunning install_approval_policy never reinstates a withdrawn rule",
    )?;

    // 6. Upgrade selection & pre-upgrade unlinked submitted order recovery on Company 2.
    let sup2 = saved(
        purchasing
            .create_supplier(
                db,
                admin,
                crate::OTHER_COMPANY,
                &NewSupplier {
                    code: "UPGRADE-SUP".into(),
                    name: "Upgrade Proof Supplier".into(),
                    ..NewSupplier::default()
                },
            )
            .await?,
        "company 2 supplier",
    )?;
    let _draft_only = saved(
        purchasing
            .create_order(
                db,
                admin,
                crate::OTHER_COMPANY,
                &NewOrder {
                    supplier_id: Some(sup2.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("1", "10.00")],
                    ..NewOrder::default()
                },
            )
            .await?,
        "company 2 draft order",
    )?;
    let _opening_only = saved(
        purchasing
            .record_opening_order(
                db,
                admin,
                crate::OTHER_COMPANY,
                &NewOpeningOrder {
                    opening_reference: "LEGACY-PO-1".into(),
                    supplier_id: Some(sup2.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("2", "10.00")],
                    ..NewOpeningOrder::default()
                },
            )
            .await?,
        "company 2 opening order",
    )?;
    check(
        !company_needs_upgrade(db, admin.tenant(), crate::OTHER_COMPANY).await?,
        "draft-only and imported opening orders do not trigger an upgraded approval rule",
    )?;

    // Simulate a pre-upgrade unlinked submitted order on Company 2.
    let legacy_draft = saved(
        purchasing
            .create_order(
                db,
                manager,
                crate::OTHER_COMPANY,
                &NewOrder {
                    supplier_id: Some(sup2.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("3", "15.00")],
                    ..NewOrder::default()
                },
            )
            .await?,
        "legacy pre-upgrade draft",
    )?;
    db.get()
        .await?
        .batch_execute(&format!(
            "BEGIN; \
             INSERT INTO supply_chain_purchasing_order_events(tenant_id,company_id,order_id,from_status,to_status,actor_user_id) \
             VALUES({}, {}, {}, 'draft', 'submitted', {}); \
             UPDATE supply_chain_purchasing_orders \
             SET status='submitted',submitted_by_user_id={},submitted_at=clock_timestamp() AT TIME ZONE 'UTC' \
             WHERE id={}; \
             COMMIT;",
            admin.tenant(),
            crate::OTHER_COMPANY,
            legacy_draft.id,
            manager.user(),
            manager.user(),
            legacy_draft.id,
        ))
        .await?;
    // Without a rule on Company 2 yet, submit_order refuses silent auto-approval!
    check(
        matches!(
            purchasing
                .submit_order(db, manager, crate::OTHER_COMPANY, legacy_draft.id)
                .await?,
            Outcome::Refused(Refusal::ApprovalRuleRequired)
        ),
        "pre-upgrade unlinked submitted order is never silently auto-approved without a rule",
    )?;
    let returned_before_upgrade = saved(
        purchasing
            .create_order(
                db,
                manager,
                crate::OTHER_COMPANY,
                &NewOrder {
                    supplier_id: Some(sup2.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("1", "12.00")],
                    ..NewOrder::default()
                },
            )
            .await?,
        "order submitted then returned to draft before upgrade",
    )?;
    let cancelled_before_upgrade = saved(
        purchasing
            .create_order(
                db,
                manager,
                crate::OTHER_COMPANY,
                &NewOrder {
                    supplier_id: Some(sup2.id),
                    currency_code: "MYR".into(),
                    lines: vec![mk_line("1", "13.00")],
                    ..NewOrder::default()
                },
            )
            .await?,
        "order submitted then cancelled before upgrade",
    )?;
    db.get()
        .await?
        .batch_execute(&format!(
            "BEGIN; \
             INSERT INTO supply_chain_purchasing_order_events(tenant_id,company_id,order_id,from_status,to_status,actor_user_id) \
             VALUES({t},{c},{returned},'draft','submitted',{u}), \
                    ({t},{c},{cancelled},'draft','submitted',{u}); \
             UPDATE supply_chain_purchasing_orders \
             SET status='submitted',submitted_by_user_id={u},submitted_at=clock_timestamp() AT TIME ZONE 'UTC' \
             WHERE id IN ({returned},{cancelled}); \
             INSERT INTO supply_chain_purchasing_order_events(tenant_id,company_id,order_id,from_status,to_status,actor_user_id) \
             VALUES({t},{c},{returned},'submitted','draft',{u}), \
                    ({t},{c},{cancelled},'submitted','cancelled',{u}); \
             UPDATE supply_chain_purchasing_orders \
             SET status='draft',submitted_by_user_id=NULL,submitted_at=NULL \
             WHERE id={returned}; \
             UPDATE supply_chain_purchasing_orders \
             SET status='cancelled',cancelled_at=clock_timestamp() AT TIME ZONE 'UTC' \
             WHERE id={cancelled}; \
             COMMIT;",
            t = admin.tenant(),
            c = crate::OTHER_COMPANY,
            u = manager.user(),
            returned = returned_before_upgrade.id,
            cancelled = cancelled_before_upgrade.id,
        ))
        .await?;
    let returned_before_upgrade = purchasing
        .get_order(
            db,
            manager,
            crate::OTHER_COMPANY,
            returned_before_upgrade.id,
        )
        .await?
        .ok_or(Error::NotFound)?;
    let cancelled_before_upgrade = purchasing
        .get_order(
            db,
            manager,
            crate::OTHER_COMPANY,
            cancelled_before_upgrade.id,
        )
        .await?
        .ok_or(Error::NotFound)?;
    check(
        returned_before_upgrade.status == OrderStatus::Draft
            && returned_before_upgrade.submitted_by_user_id.is_none()
            && returned_before_upgrade.approved_by_user_id.is_none()
            && returned_before_upgrade.amendment_count == 0
            && upgrade_selects(
                db,
                admin.tenant(),
                crate::OTHER_COMPANY,
                returned_before_upgrade.id,
            )
            .await?,
        "a submitted order later returned to draft still selects the upgraded approval rule",
    )?;
    check(
        cancelled_before_upgrade.status == OrderStatus::Cancelled
            && cancelled_before_upgrade.submitted_by_user_id == Some(manager.user())
            && cancelled_before_upgrade.approved_by_user_id.is_none()
            && cancelled_before_upgrade.amendment_count == 0
            && upgrade_selects(
                db,
                admin.tenant(),
                crate::OTHER_COMPANY,
                cancelled_before_upgrade.id,
            )
            .await?,
        "an order cancelled before approval still selects the upgraded approval rule",
    )?;
    // Run the migration's upgrade policy installation query for Company 2.
    install_upgrade_rule(db, admin.tenant(), crate::OTHER_COMPANY).await?;
    let routed_after_return = saved(
        purchasing
            .submit_order(
                db,
                manager,
                crate::OTHER_COMPANY,
                returned_before_upgrade.id,
            )
            .await?,
        "submit after upgrade sees the returned order's history",
    )?;
    check(
        routed_after_return.status == OrderStatus::Submitted
            && routed_after_return.approval_pending,
        "history of a returned order preserves approval instead of confirming directly",
    )?;
    let returned_again = vote(
        db,
        services,
        admin,
        crate::OTHER_COMPANY,
        returned_before_upgrade.id,
        false,
        "Clear the upgrade proof",
    )
    .await?;
    check(
        returned_again.status == OrderStatus::Draft && !returned_again.approval_pending,
        "the upgrade proof order returns to draft",
    )?;
    let routed_legacy = saved(
        purchasing
            .submit_order(db, manager, crate::OTHER_COMPANY, legacy_draft.id)
            .await?,
        "route pre-upgrade submitted order into upgraded Workflow rule",
    )?;
    check(
        routed_legacy.status == OrderStatus::Submitted
            && routed_legacy.approval_pending
            && routed_legacy.submitted_by_user_id == Some(manager.user()),
        "pre-upgrade submitted order routes into Workflow keeping original submitter",
    )?;
    check(
        vote(
            db,
            services,
            manager,
            crate::OTHER_COMPANY,
            legacy_draft.id,
            true,
            "",
        )
        .await
        .is_err(),
        "original submitter still cannot approve their pre-upgrade submitted order",
    )?;
    let approved_legacy = vote(
        db,
        services,
        admin,
        crate::OTHER_COMPANY,
        legacy_draft.id,
        true,
        "",
    )
    .await?;
    check(
        approved_legacy.status == OrderStatus::Approved
            && approved_legacy.approved_by_user_id == Some(admin.user()),
        "independent reviewer approves upgraded pre-upgrade order",
    )?;
    withdraw_rule(db, services, admin, crate::OTHER_COMPANY).await?;

    accounts.logout(db, &login.token, &login.csrf).await?;
    accounts
        .logout(db, &admin_login.token, &admin_login.csrf)
        .await?;
    println!("order_review: direct confirmation, fencing, fail-closed pointer, withdrawal, recall and upgrade proofs passed");
    Ok(())
}
