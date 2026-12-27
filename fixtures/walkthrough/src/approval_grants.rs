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
    for code in ["tenant_admin", bilibi_authz::STAFF_ROLE] {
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
        if manages {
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
        check_cases(
            db,
            services,
            &logged_admin,
            &admin_login.token,
            &scope,
            &login.token,
            manages,
        )
        .await?;
        accounts.logout(db, &login.token, &login.csrf).await?;
        grants
            .assign_role(db, admin, ACCOUNT, role.id, false)
            .await?;
    }
    accounts
        .logout(db, &admin_login.token, &admin_login.csrf)
        .await?;
    Ok(())
}

async fn check_cases(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    admin_token: &str,
    scope: &Scope,
    token: &str,
    manages: bool,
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
        let expected = if manages {
            match read {
                Ok((id, _)) => id,
                Err(Error::NotFound) => 0,
                Err(error) => return Err(error),
            }
        } else {
            check(matches!(read, Err(Error::Forbidden)), key)?;
            engine.approval_policy(db, admin, key, COMPANY).await?.0
        };
        let call = Call {
            scope,
            credential: token,
            service: "base/workflow.approval-pages",
            event: &format!("approval.{}", case.policy_contract),
            contract: case.policy_contract,
        };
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
        if manages {
            publish.map_err(|_| Error::Internal)?;
            check(
                engine.approval_policy(db, scope, key, COMPANY).await?.0 != expected,
                key,
            )?;
        } else {
            let withdrawal = json!({
                "company": COMPANY, "expected": expected,
                "reason": "End the approval requirement", "withdraw": true,
            });
            let withdraw = pages.submit(db, &call, withdrawal.clone()).await;
            for result in [publish, withdraw] {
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
            pages
                .submit(
                    db,
                    &Call {
                        scope: admin,
                        credential: admin_token,
                        ..call
                    },
                    withdrawal,
                )
                .await
                .map_err(|_| Error::Internal)?;
        }
    }
    Ok(())
}
