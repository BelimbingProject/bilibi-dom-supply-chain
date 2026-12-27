//! Exercise the rules page contracts before the three case walkthroughs.
use crate::{staff_admin, Grants, Services, COMPANY, TENANT};
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    NewTaxCode, Purchasing, CONFIGURE, ORDER_APPROVAL_CASE, REQUEST_APPROVAL_CASE,
    RETURN_APPROVAL_CASE, SERVICE,
};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_user::UserService;
use bilibi_workflow::{Contribution, Engine, CONTRIBUTIONS};
use serde_json::json;

const ACCOUNT: i64 = 3;
const RULES: &str = "supply-chain.purchasing.approval.manage";

enum RuleCheck {
    Publish,
    StaffDenials,
    Withdraw,
}

fn check(ok: bool, what: &str) -> Result<()> {
    if !ok {
        eprintln!("Purchasing approval grants: {what}");
        return Err(Error::Internal);
    }
    Ok(())
}

pub(super) async fn run(db: &mut Db, services: &Services, admin: &Scope) -> Result<()> {
    let managers: Vec<_> = bilibi_authz::vocabulary()?
        .roles
        .iter()
        .filter(|(_, role)| role.capabilities.contains(RULES))
        .map(|(code, _)| *code)
        .collect();
    check(
        managers == ["tenant_admin", "tenant_owner"],
        "default rule managers",
    )?;
    let roles = bilibi_authz::roles::coded_roles(&**db.get().await?, admin).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let actor = services
        .get::<Authentication>("base/tenancy.authentication")?
        .authenticate(&**db.get().await?, TENANT, ACCOUNT, "walkthrough".into())
        .await?;
    staff_admin(db, services, &actor, "Purchasing rule administrator").await?;
    let accounts = services.get::<UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    for (code, rule_check) in [
        ("tenant_admin", RuleCheck::Publish),
        (bilibi_authz::STAFF_ROLE, RuleCheck::StaffDenials),
        ("tenant_admin", RuleCheck::Withdraw),
    ] {
        let role = roles
            .iter()
            .find(|role| role.code == code)
            .ok_or(Error::NotFound)?;
        grants
            .assign_role(db, admin, ACCOUNT, role.id, true)
            .await?;
        let login = accounts
            .login(
                db,
                "staff@example.test",
                bilibi_walkthrough_fixture::PASSWORD,
            )
            .await
            .map_err(|_| Error::Internal)?;
        let scope = sessions.check(&**db.get().await?, &login.token).await?;
        let manages = code == "tenant_admin";
        let held = bilibi_authz::effective_capabilities(&**db.get().await?, &scope).await?;
        check(
            held.contains(RULES) == manages
                && held.contains(CONFIGURE) != manages
                && held.contains("workflow.approvals.view"),
            code,
        )?;
        if matches!(rule_check, RuleCheck::Publish) {
            let tax = NewTaxCode {
                code: "RULE".into(),
                name: "Rule proof".into(),
                rate: "5".into(),
                ..Default::default()
            };
            check(
                matches!(
                    services
                        .get::<Purchasing>(SERVICE)?
                        .create_tax_code(db, &scope, COMPANY, &tax)
                        .await,
                    Err(Error::Forbidden)
                ),
                "rule management does not grant purchasing setup",
            )?;
        }
        check_cases(db, services, admin, &scope, &login.token, rule_check).await?;
        accounts.logout(db, &login.token, &login.csrf).await?;
        grants
            .assign_role(db, admin, ACCOUNT, role.id, false)
            .await?;
    }
    Ok(())
}

async fn check_cases(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    scope: &Scope,
    token: &str,
    rule_check: RuleCheck,
) -> Result<()> {
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let pages = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let entries = services.catalog()?.entries::<Contribution>(CONTRIBUTIONS)?;
    for key in [
        REQUEST_APPROVAL_CASE,
        ORDER_APPROVAL_CASE,
        RETURN_APPROVAL_CASE,
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry.id == key)
            .ok_or(Error::Internal)?;
        let Contribution::ApprovalCase(case) = entry.get::<Contribution>()? else {
            return Err(Error::Internal);
        };
        check(
            case.review_capability == CONFIGURE && case.policy_capability == RULES,
            key,
        )?;
        let read = engine.approval_policy(db, scope, key, COMPANY).await;
        let expected = match rule_check {
            RuleCheck::Publish => match read {
                Ok(_) => {
                    eprintln!("Purchasing approval grants: {key} already has a rule");
                    return Err(Error::Internal);
                }
                Err(Error::NotFound) => 0,
                Err(error) => return Err(error),
            },
            RuleCheck::StaffDenials => {
                check(matches!(read, Err(Error::Forbidden)), key)?;
                engine.approval_policy(db, admin, key, COMPANY).await?.0
            }
            RuleCheck::Withdraw => read?.0,
        };
        let call = Call {
            scope,
            credential: token,
            service: "base/workflow.approval-pages",
            event: &format!("approval.{}", case.policy_contract),
            contract: case.policy_contract,
        };
        let withdrawal = json!({
            "company": COMPANY, "expected": expected,
            "reason": "End the approval requirement", "withdraw": true,
        });
        if matches!(rule_check, RuleCheck::Withdraw) {
            pages
                .submit(db, &call, withdrawal)
                .await
                .map_err(|_| Error::Internal)?;
            check(
                matches!(
                    engine.approval_policy(db, scope, key, COMPANY).await,
                    Err(Error::NotFound)
                ),
                key,
            )?;
            continue;
        }
        let policy =
            serde_json::to_string(&(case.default_policy)(case)).map_err(|_| Error::Invalid)?;
        let publish = pages
            .submit(
                db,
                &call,
                json!({
                    "company": COMPANY, "expected": expected,
                    "reason": "Require independent purchasing approval", "policy": policy,
                }),
            )
            .await;
        if matches!(rule_check, RuleCheck::StaffDenials) {
            for result in [publish, pages.submit(db, &call, withdrawal).await] {
                check(
                    matches!(
                        result,
                        Err(bilibi_agent_api::Error::Forbidden
                            | bilibi_agent_api::Error::Backend(Error::Forbidden))
                    ),
                    key,
                )?;
            }
            check(
                engine.approval_policy(db, admin, key, COMPANY).await?.0 == expected,
                key,
            )?;
        } else {
            publish.map_err(|_| Error::Internal)?;
            check(
                engine.approval_policy(db, scope, key, COMPANY).await?.0 != expected,
                key,
            )?;
        }
    }
    Ok(())
}
