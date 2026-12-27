//! Exercise the same policy, decision and recall contracts as the Workflow pages.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    default_return_approval_rules, GoodsReturn, Purchasing, RETURN_APPROVAL_CASE,
    RETURN_APPROVAL_DECIDE, RETURN_APPROVAL_POLICY_CONTRACT, RETURN_APPROVAL_RECALL_CONTRACT,
    SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_user::UserService;
use bilibi_workflow::{
    ActionRequest, ApprovalComparison, ApprovalCondition, ApprovalFact, ApprovalPolicy,
    ApprovalPolicyChange, ApprovalRule, Engine,
};
use serde_json::{json, Value};

pub(crate) async fn publish_rule(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
) -> Result<i64> {
    let policy = default_return_approval_rules();
    let mut cover = policy.clone();
    cover.stages[0].seats[0].delegation = true;
    let mut threshold = policy.clone();
    threshold.rules.push(ApprovalRule {
        when: vec![ApprovalCondition {
            fact: "amount".into(),
            comparison: ApprovalComparison::AtLeast,
            value: ApprovalFact::Money {
                currency: "MYR".into(),
                value: "10".into(),
            },
        }],
        stages: policy.stages.clone(),
    });
    for unsupported in [cover, threshold] {
        super::check(
            matches!(
                publish(db, services, actor, company, unsupported).await,
                Err(Error::Invalid)
            ),
            "purchase return rules refuse delegation and amount routing",
        )?;
    }
    publish(db, services, actor, company, policy).await
}

async fn publish(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
    policy: ApprovalPolicy,
) -> Result<i64> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let current = match engine
        .approval_policy(db, actor, RETURN_APPROVAL_CASE, company)
        .await
    {
        Ok((id, _)) => (id != 0).then_some(id),
        Err(Error::NotFound) => None,
        Err(e) => return Err(e),
    };
    let c = db.get_mut().await?;
    let mut tx = mutations
        .begin(c, actor.mutation_context(RETURN_APPROVAL_POLICY_CONTRACT))
        .await?;
    let id = engine
        .publish_approval_policy_in(
            &mut tx,
            actor,
            ApprovalPolicyChange {
                case: RETURN_APPROVAL_CASE,
                company,
                expected: current,
                policy,
                reason: "Require independent purchase return approval",
            },
        )
        .await?;
    tx.commit().await?;
    Ok(id)
}

pub(super) async fn withdraw_rule(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
) -> Result<()> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let current = match engine
        .approval_policy(db, actor, RETURN_APPROVAL_CASE, company)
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
                event: "approval.supply_chain.purchasing.return.approval.rules",
                contract: RETURN_APPROVAL_POLICY_CONTRACT,
            },
            json!({
                "company": company,
                "expected": current,
                "withdraw": true,
                "reason": "New purchase returns no longer require approval",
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
    company_id: i64,
    return_id: i64,
    approve: bool,
    reason: &str,
) -> Result<GoodsReturn> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let workflow = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let current = purchasing
        .get_return(db, actor, company_id, return_id)
        .await?
        .ok_or(Error::NotFound)?;
    let approval_id = current.approval_request_id.ok_or(Error::Invalid)?;
    let detail = workflow.approval_detail(db, actor, approval_id).await?;
    let stage = &detail.request.stages[detail.request.stage_index];
    let seat = &stage.seats[0];
    let mut action = ActionRequest::new(
        RETURN_APPROVAL_DECIDE,
        format!(
            "walkthrough:return-decide:{approval_id}:v{}:{}:{approve}",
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
        .execute_action(db, actor, RETURN_APPROVAL_CASE, return_id, action)
        .await?;
    purchasing
        .get_return(db, actor, company_id, return_id)
        .await?
        .ok_or(Error::NotFound)
}

pub(super) async fn recall(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company_id: i64,
    return_id: i64,
    reason: &str,
) -> Result<GoodsReturn> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let current = purchasing
        .get_return(db, actor, company_id, return_id)
        .await?
        .ok_or(Error::NotFound)?;
    let approval_id = current.approval_request_id.ok_or(Error::NotFound)?;
    let history = engine
        .approval_history(db, actor, approval_id, 0, 1)
        .await?;
    let c = db.get_mut().await?;
    let mut tx = mutations
        .begin(c, actor.mutation_context(RETURN_APPROVAL_RECALL_CONTRACT))
        .await?;
    engine
        .recall_approval_in(&mut tx, actor, approval_id, history.request.version, reason)
        .await?;
    tx.commit().await?;
    purchasing
        .get_return(db, actor, company_id, return_id)
        .await?
        .ok_or(Error::NotFound)
}

pub(super) async fn exclude_editor(
    db: &mut Db,
    services: &Services,
    submitter: &Scope,
    editor: &Scope,
    company: i64,
    order: i64,
    line: i64,
) -> Result<()> {
    use super::{check, saved, NewGoodsReturn, ReturnLineInput};

    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let mut input = NewGoodsReturn {
        order_id: Some(order),
        reason: "Incorrect size".into(),
        lines: vec![ReturnLineInput {
            order_line_id: line,
            quantity: "2".into(),
        }],
    };
    let draft = saved(
        purchasing
            .create_return(db, submitter, company, &input)
            .await?,
        "editor draft",
    )?;
    input.lines[0].quantity = "1".into();
    saved(
        purchasing
            .update_return(db, editor, company, draft.id, &input)
            .await?,
        "another person edits quantity",
    )?;
    saved(
        purchasing
            .submit_return(db, submitter, company, draft.id)
            .await?,
        "submit edited return",
    )?;
    check(
        vote(db, services, editor, company, draft.id, true, "")
            .await
            .is_err(),
        "a draft editor cannot approve a return another person submits",
    )?;
    recall(
        db,
        services,
        submitter,
        company,
        draft.id,
        "Keep these goods",
    )
    .await?;
    saved(
        purchasing
            .cancel_return(db, submitter, company, draft.id)
            .await?,
        "release held goods",
    )?;
    Ok(())
}

pub(super) async fn outbox_snapshots(db: &Db, order_id: i64) -> Result<Vec<Value>> {
    Ok(db
        .get()
        .await?
        .query(
            "SELECT payload FROM base_events \
             WHERE publisher='supply_chain/purchasing' AND subject=$1 \
               AND name='supply_chain/purchasing.order_status_changed' \
             ORDER BY id",
            &[&format!("order:{order_id}")],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}
