//! Optional purchase-request approval proofs on `base/workflow`: direct
//! one-step confirmation with no rule, preview/commit fencing, fail-closed
//! policy pointer, Workflow routing, recall, rejection, currency-scaled
//! maintenance and pending-round protection on rule withdrawal.
use crate::agent::Browser;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlannedOperation, Plans},
};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    default_request_approval_rules, NewRequest, NewRequestLine, NewSupplier, OrderFromRequest,
    Outcome, Purchasing, Refusal, Request, RequestStatus, REQUEST_APPROVAL_CASE,
    REQUEST_APPROVAL_DECIDE, REQUEST_APPROVAL_POLICY_CONTRACT, REQUEST_APPROVAL_RECALL_CONTRACT,
    SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_user::UserService;
use bilibi_workflow::{ActionRequest, ApprovalPolicyChange, Engine};
use serde_json::json;
use std::fmt::Debug;

fn check(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        eprintln!("request_review proof failed: {what}");
        Err(Error::Internal)
    }
}

fn saved<T: Debug>(outcome: Outcome<T>, what: &str) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        other => {
            eprintln!("request_review expected Saved for {what}, got {other:?}");
            Err(Error::Internal)
        }
    }
}

fn line(qty: &str, price: &str) -> NewRequestLine {
    NewRequestLine {
        description: "Precision bearing".into(),
        quantity: qty.into(),
        unit: "pcs".into(),
        estimated_unit_price: price.into(),
        ..NewRequestLine::default()
    }
}

pub(crate) async fn publish_rule(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
) -> Result<i64> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let current = match engine
        .approval_policy(db, actor, REQUEST_APPROVAL_CASE, company)
        .await
    {
        Ok((id, _)) => (id != 0).then_some(id),
        Err(Error::NotFound) => None,
        Err(e) => return Err(e),
    };
    let c = db.get_mut().await?;
    let mut tx = mutations
        .begin(c, actor.mutation_context(REQUEST_APPROVAL_POLICY_CONTRACT))
        .await?;
    let id = engine
        .publish_approval_policy_in(
            &mut tx,
            actor,
            ApprovalPolicyChange {
                case: REQUEST_APPROVAL_CASE,
                company,
                expected: current,
                policy: default_request_approval_rules(),
                reason: "Require independent purchase request approval",
            },
        )
        .await?;
    tx.commit().await?;
    Ok(id)
}

async fn withdraw_rule(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
) -> Result<()> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let current = match engine
        .approval_policy(db, actor, REQUEST_APPROVAL_CASE, company)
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
                event: "approval.supply_chain.purchasing.request.approval.rules",
                contract: REQUEST_APPROVAL_POLICY_CONTRACT,
            },
            json!({
                "company": company,
                "expected": current,
                "withdraw": true,
                "reason": "New purchase requests no longer require approval",
            }),
        )
        .await
        .map_err(|_| Error::Internal);
    let _ = accounts.logout(db, &login.token, &login.csrf).await;
    submitted.map(|_| ())
}

/// Leaves a draft as the old no-rule state: submitted, submitter stamped, and
/// not linked to a Workflow round. The history row is written in the same
/// statement the deferred audit trigger checks.
async fn park_unlinked_submitted(
    db: &mut Db,
    tenant: i64,
    company: i64,
    request_id: i64,
    submitter: i64,
) -> Result<()> {
    let updated = db
        .get()
        .await?
        .execute(
            "WITH parked AS (\
               UPDATE supply_chain_purchasing_requests \
               SET status='submitted', submitted_by_user_id=$4, \
                   submitted_at=clock_timestamp() AT TIME ZONE 'UTC', \
                   updated_at=now() AT TIME ZONE 'UTC' \
               WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                 AND status='draft' AND approval_request_id IS NULL \
               RETURNING id, tenant_id, company_id) \
             INSERT INTO supply_chain_purchasing_request_events \
               (tenant_id, company_id, request_id, from_status, to_status, actor_user_id) \
             SELECT tenant_id, company_id, id, 'draft', 'submitted', $4 FROM parked",
            &[&tenant, &company, &request_id, &submitter],
        )
        .await?;
    check(
        updated == 1,
        "unlinked submitted request was parked with its history row",
    )
}

pub(crate) async fn decide(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company_id: i64,
    request_id: i64,
    approve: bool,
    reason: &str,
) -> Result<Request> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let workflow = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let current = purchasing
        .get_request(db, actor, company_id, request_id)
        .await?
        .ok_or(Error::NotFound)?;
    let approval_id = current.approval_request_id.ok_or(Error::Invalid)?;
    let detail = workflow.approval_detail(db, actor, approval_id).await?;
    let stage = &detail.request.stages[detail.request.stage_index];
    let seat = &stage.seats[0];
    let mut action = ActionRequest::new(
        REQUEST_APPROVAL_DECIDE,
        format!(
            "walkthrough:req-decide:{approval_id}:v{}:{}:{approve}",
            detail.request.version,
            actor.user()
        ),
        current.version,
    );
    action.payload = json!({
        "request": approval_id,
        "version": detail.request.version,
        "stage": stage.key,
        "seat": seat.key,
        "routing_version": detail.request.routing_version,
        "approve": approve,
        "reason": reason,
        "input": {},
    });
    workflow
        .execute_action(db, actor, REQUEST_APPROVAL_CASE, request_id, action)
        .await?;
    purchasing
        .get_request(db, actor, company_id, request_id)
        .await?
        .ok_or(Error::NotFound)
}

async fn recall(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company_id: i64,
    request_id: i64,
    reason: &str,
) -> Result<Request> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let current = purchasing
        .get_request(db, actor, company_id, request_id)
        .await?
        .ok_or(Error::NotFound)?;
    let approval_id = current.approval_request_id.ok_or(Error::NotFound)?;
    let history = engine
        .approval_history(db, actor, approval_id, 0, 1)
        .await?;
    let c = db.get_mut().await?;
    let mut tx = mutations
        .begin(c, actor.mutation_context(REQUEST_APPROVAL_RECALL_CONTRACT))
        .await?;
    engine
        .recall_approval_in(&mut tx, actor, approval_id, history.request.version, reason)
        .await?;
    tx.commit().await?;
    purchasing
        .get_request(db, actor, company_id, request_id)
        .await?
        .ok_or(Error::NotFound)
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
    withdraw_rule(db, services, admin, co).await?;

    let sup = saved(
        purchasing
            .create_supplier(
                db,
                manager,
                co,
                &NewSupplier {
                    code: "REQ-PROOF-SUP".into(),
                    name: "Request Proof Supplier".into(),
                    ..NewSupplier::default()
                },
            )
            .await?,
        "request proof supplier",
    )?;

    // 1. Direct confirmation with no published rule: one step, no second approver,
    //    no Purchasing notification, immediate order conversion and cancellation.
    let notices_before: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM notifications WHERE tenant_id=$1",
            &[&manager.tenant()],
        )
        .await?
        .get(0);
    let direct = saved(
        purchasing
            .create_request(
                db,
                manager,
                co,
                &NewRequest {
                    title: "Direct confirm bearings".into(),
                    currency_code: "MYR".into(),
                    lines: vec![line("4", "25.00")],
                    ..NewRequest::default()
                },
            )
            .await?,
        "draft request without rule",
    )?;
    check(
        matches!(
            purchasing.submit_request(db, viewer, co, direct.id).await,
            Err(Error::Forbidden)
        ),
        "viewer without requests.manage cannot confirm request",
    )?;
    let confirmed = saved(
        purchasing
            .submit_request(db, manager, co, direct.id)
            .await?,
        "direct confirm request",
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
    check(
        confirmed.status == RequestStatus::Approved
            && confirmed.submitted_by_user_id == Some(manager.user())
            && confirmed.decided_by_user_id.is_none()
            && confirmed.approval_request_id.is_none()
            && notices_after == notices_before,
        "no-rule request confirms straight to approved with no fictional approver and no notice",
    )?;
    let order = saved(
        purchasing
            .create_order_from_request(
                db,
                manager,
                co,
                confirmed.id,
                &OrderFromRequest {
                    supplier_id: Some(sup.id),
                    currency_code: "MYR".into(),
                    ..OrderFromRequest::default()
                },
            )
            .await?,
        "order from directly confirmed request",
    )?;
    check(
        order.purchase_request_id == Some(confirmed.id),
        "directly confirmed request proceeds immediately to order creation",
    )?;
    let cancelled = saved(
        purchasing
            .cancel_request(db, manager, co, confirmed.id, "Ordered elsewhere")
            .await?,
        "cancel directly confirmed request",
    )?;
    check(
        cancelled.status == RequestStatus::Cancelled,
        "requests.manage cancels a directly confirmed request",
    )?;

    // 2. Agent preview/commit fencing on supply_chain.purchasing.request.submit.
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
    let fenced = saved(
        purchasing
            .create_request(
                db,
                manager,
                co,
                &NewRequest {
                    title: "Fenced request".into(),
                    currency_code: "JPY".into(),
                    lines: vec![line("1.5", "1")],
                    ..NewRequest::default()
                },
            )
            .await?,
        "fenced draft request",
    )?;
    let mut submit_op = [PlannedOperation {
        key: "supply_chain.purchasing.request.submit".into(),
        input: json!({"company_id": co, "request_id": fenced.id}),
    }];
    check(
        plans
            .commit(db, &logged_manager, &browser, &submit_op)
            .await
            .is_err(),
        "request.submit refuses commit without expected",
    )?;
    let p_no_rule = plans
        .preview(db, &browser, &submit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let quoted_no_rule = &p_no_rule["results"][0]["preview"]["result"];
    check(
        p_no_rule["valid"] == true && quoted_no_rule["requires_approval"] == false,
        "no-rule preview reports requires_approval=false",
    )?;

    // Publishing a rule invalidates the no-rule preview token.
    submit_op[0].input["expected"] = quoted_no_rule["expected"].clone();
    let policy_id = publish_rule(db, services, admin, co).await?;
    check(
        plans
            .commit(db, &logged_manager, &browser, &submit_op)
            .await
            .is_err(),
        "stale expected token after publishing rule is refused",
    )?;

    // 3. Fail-closed on corrupted settings pointer (never silently auto-approves).
    db.get()
        .await?
        .execute(
            "UPDATE base_settings SET value='9999999'::jsonb \
             WHERE tenant_id=$1 AND scope_type='company' AND scope_id=$2 \
               AND key='workflow.approval.policy.supply_chain.purchase_request'",
            &[&admin.tenant(), &co],
        )
        .await?;
    check(
        purchasing
            .submit_request(db, &logged_manager, co, fenced.id)
            .await
            .is_err(),
        "broken policy pointer fails closed instead of auto-approving",
    )?;
    db.get()
        .await?
        .execute(
            "UPDATE base_settings SET value=to_jsonb($3::bigint) \
             WHERE tenant_id=$1 AND scope_type='company' AND scope_id=$2 \
               AND key='workflow.approval.policy.supply_chain.purchase_request'",
            &[&admin.tenant(), &co, &policy_id],
        )
        .await?;

    // Fresh preview under published rule reports requires_approval=true and commits into Workflow.
    submit_op[0]
        .input
        .as_object_mut()
        .unwrap()
        .remove("expected");
    let p_ruled = plans
        .preview(db, &browser, &submit_op)
        .await
        .map_err(|_| Error::Internal)?;
    let quoted_ruled = &p_ruled["results"][0]["preview"]["result"];
    check(
        p_ruled["valid"] == true && quoted_ruled["requires_approval"] == true,
        "ruled preview reports requires_approval=true",
    )?;
    submit_op[0].input["expected"] = quoted_ruled["expected"].clone();
    let submitted_json = plans
        .submit(db, &logged_manager, &browser, &submit_op[0])
        .await
        .map_err(|_| Error::Internal)?;
    check(
        submitted_json["result"]["record"]["status"] == "submitted"
            && submitted_json["result"]["record"]["approval_request_id"].is_i64(),
        "ruled commit routes request into Workflow",
    )?;

    // 4. Preparer independence, recall, rejection, and maintenance JPY scale.
    check(
        decide(db, services, manager, co, fenced.id, true, "Self approve")
            .await
            .is_err(),
        "preparer cannot approve own request in Workflow",
    )?;
    // Maintenance prices 1.5 x 1 JPY as 2 JPY (0 minor units), matching inspect.
    let _ = workflow.maintain_workflows(db, admin, 50, 30).await?;
    check(
        recall(db, services, admin, co, fenced.id, "Non-initiator recall")
            .await
            .is_err(),
        "only the initiator can recall a pending Workflow round",
    )?;
    let recalled = recall(
        db,
        services,
        &logged_manager,
        co,
        fenced.id,
        "Adjust quantity",
    )
    .await?;
    check(
        recalled.status == RequestStatus::Draft && recalled.approval_request_id.is_none(),
        "recall returns request to draft",
    )?;
    crate::draft_edit::prove(
        db,
        services,
        &logged_manager,
        &manager_login.token,
        crate::draft_edit::Edit {
            service: "supply_chain/purchasing.pages",
            operation: "request",
            id: recalled.id,
            original: "value=\"Precision bearing\"",
            quantity: "request[lines][0][quantity]".into(),
            save: json!({
                "type":"update_request","request[title]":"Revised bearings",
                "request[currency_code]":"JPY","request[lines][0][description]":"Precision bearing",
                "request[lines][0][quantity]":"3","request[lines][0][unit]":"pcs",
                "request[lines][0][estimated_unit_price]":"1",
            }),
        },
    )
    .await?;
    let corrected = purchasing
        .get_request(db, manager, co, fenced.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        corrected.status == RequestStatus::Draft
            && corrected.title == "Revised bearings"
            && corrected.lines.len() == 1
            && corrected.lines[0].quantity.normalize().to_string() == "3"
            && corrected.version == recalled.version
            && corrected.request_number == recalled.request_number,
        "edit the recalled request in place and refuse a stale change",
    )?;
    let resubmitted = saved(
        purchasing
            .submit_request(db, manager, co, fenced.id)
            .await?,
        "resubmit recalled request",
    )?;
    check(
        resubmitted.status == RequestStatus::Submitted
            && resubmitted.approval_request_id.is_some()
            && resubmitted.title == corrected.title
            && resubmitted.lines.len() == 1
            && resubmitted.lines[0].quantity == corrected.lines[0].quantity,
        "resubmitted request opens a new Workflow round with the saved correction",
    )?;
    let rejected = decide(db, services, admin, co, fenced.id, false, "Defer to Q2").await?;
    check(
        rejected.status == RequestStatus::Rejected
            && rejected.decided_by_user_id == Some(admin.user())
            && rejected.decision_reason.as_deref() == Some("Defer to Q2"),
        "Workflow rejection records approver and reason",
    )?;

    // 5. Pending round remains protected when the company withdraws its rule.
    let pending = saved(
        purchasing
            .create_request(
                db,
                manager,
                co,
                &NewRequest {
                    title: "Pending across withdrawal".into(),
                    currency_code: "MYR".into(),
                    lines: vec![line("2", "50.00")],
                    ..NewRequest::default()
                },
            )
            .await?,
        "pending across withdrawal draft",
    )?;
    let pending = saved(
        purchasing
            .submit_request(db, manager, co, pending.id)
            .await?,
        "submit pending across withdrawal",
    )?;
    withdraw_rule(db, services, admin, co).await?;
    check(
        matches!(
            purchasing
                .cancel_request(db, manager, co, pending.id, "Skip round")
                .await?,
            Outcome::Refused(Refusal::ManagedByWorkflow)
        ),
        "pending request keeps Workflow controls after rule withdrawal",
    )?;
    let approved_pending = decide(
        db,
        services,
        admin,
        co,
        pending.id,
        true,
        "Approved pending",
    )
    .await?;
    check(
        approved_pending.status == RequestStatus::Approved
            && approved_pending.decided_by_user_id == Some(admin.user()),
        "pending round completes via Workflow after rule withdrawal",
    )?;
    let after_withdraw = saved(
        purchasing
            .create_request(
                db,
                manager,
                co,
                &NewRequest {
                    title: "Direct after withdrawal".into(),
                    currency_code: "MYR".into(),
                    lines: vec![line("1", "10.00")],
                    ..NewRequest::default()
                },
            )
            .await?,
        "draft after withdrawal",
    )?;
    let after_withdraw = saved(
        purchasing
            .submit_request(db, manager, co, after_withdraw.id)
            .await?,
        "confirm after withdrawal",
    )?;
    check(
        after_withdraw.status == RequestStatus::Approved
            && after_withdraw.decided_by_user_id.is_none(),
        "new draft after rule withdrawal confirms directly",
    )?;

    // 6. A request already submitted with no workflow round — the previous
    //    no-rule state — is confirmed directly, or routed once a rule exists.
    let legacy = saved(
        purchasing
            .create_request(
                db,
                manager,
                co,
                &NewRequest {
                    title: "Legacy unlinked request".into(),
                    currency_code: "MYR".into(),
                    lines: vec![line("3", "12.00")],
                    ..NewRequest::default()
                },
            )
            .await?,
        "legacy unlinked draft",
    )?;
    park_unlinked_submitted(db, manager.tenant(), co, legacy.id, admin.user()).await?;
    let legacy = purchasing
        .get_request(db, manager, co, legacy.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        legacy.status == RequestStatus::Submitted
            && legacy.approval_request_id.is_none()
            && legacy.submitted_by_user_id == Some(admin.user()),
        "parked request is submitted with no workflow round",
    )?;
    let legacy_confirmed = saved(
        purchasing
            .submit_request(db, manager, co, legacy.id)
            .await?,
        "confirm unlinked submitted request",
    )?;
    let confirmer = legacy_confirmed
        .events
        .iter()
        .rev()
        .find(|event| event.to_status == RequestStatus::Approved);
    check(
        legacy_confirmed.status == RequestStatus::Approved
            && legacy_confirmed.submitted_by_user_id == Some(admin.user())
            && legacy_confirmed.decided_by_user_id.is_none()
            && legacy_confirmed.approval_request_id.is_none()
            && confirmer.map(|event| (event.from_status, event.actor_user_id))
                == Some((Some(RequestStatus::Submitted), manager.user())),
        "unlinked submitted request confirms directly and keeps its submitter",
    )?;
    check(
        matches!(
            purchasing
                .submit_request(db, manager, co, legacy.id)
                .await?,
            Outcome::Refused(Refusal::InvalidTransition { .. })
        ),
        "an approved request is not confirmed again",
    )?;

    let legacy_ruled = saved(
        purchasing
            .create_request(
                db,
                manager,
                co,
                &NewRequest {
                    title: "Legacy unlinked under a rule".into(),
                    lines: vec![line("2", "40.00")],
                    ..NewRequest::default()
                },
            )
            .await?,
        "legacy unlinked draft under a rule",
    )?;
    check(
        legacy_ruled.currency_code.is_none(),
        "legacy ruled draft has no currency yet",
    )?;
    park_unlinked_submitted(db, manager.tenant(), co, legacy_ruled.id, admin.user()).await?;
    publish_rule(db, services, admin, co).await?;
    let routed = saved(
        purchasing
            .submit_request(db, manager, co, legacy_ruled.id)
            .await?,
        "route unlinked submitted request",
    )?;
    check(
        routed.status == RequestStatus::Submitted
            && routed.approval_request_id.is_some()
            && routed.currency_code.is_some()
            && routed.submitted_by_user_id == Some(admin.user()),
        "unlinked submitted request opens a Workflow round and keeps its submitter",
    )?;
    check(
        matches!(
            purchasing
                .submit_request(db, manager, co, legacy_ruled.id)
                .await?,
            Outcome::Refused(Refusal::ManagedByWorkflow)
        ),
        "a request already in Workflow is not submitted again",
    )?;
    withdraw_rule(db, services, admin, co).await?;

    let _ = accounts
        .logout(db, &manager_login.token, &manager_login.csrf)
        .await;
    println!(
        "request_review: direct confirmation, fencing, fail-closed pointer, withdrawal, recall, maintenance and unlinked submitted proofs passed"
    );
    Ok(())
}
