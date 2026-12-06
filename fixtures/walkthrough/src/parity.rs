//! One supplier create through the page contract and the same operation
//! through the plan service, then a caller without the capability.
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_core::agent::{AgentAccess, AgentClaims, Decision, OAuthError, CLIENT_ID};
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_tenancy::ProofFuture;
use serde_json::{json, Value};
use std::time::Duration;
use tokio_postgres::Transaction;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const KEY: &str = "supply_chain.purchasing.supplier.create";
const CONFIGURE: &str = "supply_chain.receiving.configure";
const CONNECTION_NAME: &str = "Supply Chain parity walkthrough";
const BROWSER_NAME: &str = "Parity browser";
const AGENT_NAME: &str = "Parity agent";
const PAGES: &str = "supply_chain/purchasing.pages";

struct Session<'a> {
    sessions: &'a Sessions,
    token: &'a str,
}
impl PlanAuthority for Session<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.sessions.hold(tx, self.token).await?,
                credential_binding: format!("browser:{}", self.token),
            })
        })
    }
}

struct Agent<'a> {
    access: &'a AgentAccess,
    claims: AgentClaims,
}

impl PlanAuthority for Agent<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            let scope = self
                .access
                .prove(tx, &self.claims, true, CONNECTION_NAME, None)
                .await
                .map_err(|error| match error {
                    OAuthError::Other(error) => error,
                    _ => bilibi_database::Error::Unauthorized,
                })?;
            Ok(PlanIdentity {
                scope,
                credential_binding: format!("agent-connection:{}", self.claims.connection),
            })
        })
    }
}

fn input(code: &str, name: &str) -> Value {
    json!({"company_id": 1, "code": code, "name": name})
}

async fn count(db: &Db) -> Result<i64> {
    Ok(db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_suppliers WHERE tenant_id=1 AND company_id=1",
            &[],
        )
        .await?
        .get(0))
}

/// Audit of one create, with `id` removed and the code and name blanked so
/// two doors can be compared.
async fn history(db: &Db, code: &str, name: &str) -> Result<(String, Value, String)> {
    let row = db.get().await?.query_one(
        "SELECT event, auditable_type, old_values, new_values, trace_id FROM base_audit_mutations WHERE tenant_id=1 AND auditable_type='supply_chain.purchasing.supplier' AND new_values->>'code'=$1",
        &[&code],
    ).await?;
    let event: String = row.get(0);
    let auditable: String = row.get(1);
    let old: Value = row.get(2);
    let mut new_values: Value = row.get(3);
    let trace: String = row.get(4);
    if event != "created" || auditable != "supply_chain.purchasing.supplier" || old != json!({}) {
        return Err(format!("{code} audit was {event} {auditable} {old}").into());
    }
    if new_values["name"] != name {
        return Err(format!("{code} history did not retain the submitted name").into());
    }
    let object = new_values.as_object_mut().ok_or("audit new_values")?;
    object.remove("id");
    object.remove("party_id");
    object.insert("code".into(), json!(""));
    object.insert("name".into(), json!(""));
    Ok((event, new_values, trace))
}

async fn actions(db: &Db, trace: &str) -> Result<Vec<String>> {
    Ok(db
        .get()
        .await?
        .query(
            "SELECT event FROM base_audit_actions WHERE tenant_id=1 AND trace_id=$1 ORDER BY id",
            &[&trace],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(super) async fn run(db: &mut Db, services: &Services) -> Result<()> {
    let accounts = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let pages = services.get::<PageContracts>("base/agent_api.pages")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let registered = registry
        .operations
        .get(KEY)
        .ok_or("supplier create is not registered")?;
    if !registered.definition.step_up.is_empty()
        || registered.definition.channels.json() != json!("every")
    {
        return Err("supplier create must serve every door with no step-up".into());
    }

    let login = accounts
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let manager = sessions.check(&**db.get().await?, &login.token).await?;
    let access = services.get::<AgentAccess>("core/agent.grants")?;
    let device = access.start_device(db, CLIENT_ID, CONNECTION_NAME).await?;
    access
        .decide(db, &manager, &device.user_code, Decision::Approve)
        .await?;
    tokio::time::sleep(Duration::from_secs(device.interval.try_into()?)).await;
    let tokens = access.exchange(db, CLIENT_ID, &device.device_code).await?;
    let claims = access.authenticate(db, &tokens.access_token, None).await?;
    let agent_scope = access.seal(db, &claims, CONNECTION_NAME, None).await?;
    let agent = Agent {
        access: &access,
        claims,
    };
    let browser = pages
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: PAGES,
                event: "save_supplier",
                contract: KEY,
            },
            input("PARITY-BROWSER", BROWSER_NAME),
        )
        .await?;
    let ops = [
        PlannedOperation {
            key: KEY.into(),
            input: input("PARITY-AGENT", AGENT_NAME),
        },
        PlannedOperation {
            key: CONFIGURE.into(),
            input: json!({"company_id": 1, "over_receipt_tolerance_percent": "7.625"}),
        },
    ];
    let review = plans.preview(db, &agent, &ops).await?;
    if review["valid"] != true {
        return Err(format!("mixed-module plan did not preview: {review}").into());
    }
    let committed = plans.commit(db, &agent_scope, &agent, &ops).await?;
    let browser_row = &browser["result"]["record"];
    let agent_row = &committed["results"][0]["result"]["result"]["record"];
    let setting = &committed["results"][1]["result"]["result"]["record"];
    if browser_row["code"] != "PARITY-BROWSER"
        || browser_row["name"] != BROWSER_NAME
        || browser_row["active"] != true
        || agent_row["code"] != "PARITY-AGENT"
        || agent_row["name"] != AGENT_NAME
        || agent_row["active"] != true
        || setting["over_receipt_tolerance_percent"] != "7.625"
        || setting["set_by_user_id"] != agent_scope.user()
        || setting.get("set_by_impersonator_id").is_some()
    {
        return Err(format!("envelopes {browser} {committed}").into());
    }
    let (browser_event, browser_history, browser_trace) =
        history(db, "PARITY-BROWSER", BROWSER_NAME).await?;
    let (agent_event, agent_history, trace) = history(db, "PARITY-AGENT", AGENT_NAME).await?;
    if browser_event != agent_event || browser_history != agent_history {
        return Err(format!("history differed: {browser_history} {agent_history}").into());
    }
    if actions(db, &browser_trace).await? != [KEY] {
        return Err("browser create did not record the supplier operation".into());
    }
    let mutations = db.get().await?.query(
        "SELECT auditable_type, event, new_values FROM base_audit_mutations WHERE tenant_id=1 AND trace_id=$1 AND auditable_type LIKE 'supply_chain.%' ORDER BY id",
        &[&trace],
    ).await?;
    let action_events = actions(db, &trace).await?;
    let actual = mutations
        .iter()
        .zip(&action_events)
        .map(|(mutation, action)| {
            let kind: String = mutation.get(0);
            let event: String = mutation.get(1);
            let values: Value = mutation.get(2);
            (kind, event, values, action)
        })
        .collect::<Vec<_>>();
    if mutations.len() != 2
        || action_events.len() != 2
        || actual[0].0 != "supply_chain.purchasing.supplier"
        || actual[0].1 != "created"
        || actual[0].2["code"] != "PARITY-AGENT"
        || actual[0].3.as_str() != KEY
        || actual[1].0 != "supply_chain.receiving.setting"
        || actual[1].1 != "created"
        || actual[1].2["over_receipt_tolerance_percent"] != "7.625"
        || actual[1].3.as_str() != CONFIGURE
    {
        return Err(format!(
            "mixed plan audit did not pair each mutation with its action: {actual:?}"
        )
        .into());
    }
    let listed = registry
        .read(
            db,
            &manager,
            "supply_chain.purchasing.supplier.list",
            &json!({"company_id": 1}),
        )
        .await?;
    let records = listed["result"]["records"]
        .as_array()
        .ok_or("supplier list has no records")?;
    if !records
        .iter()
        .any(|row| row["code"] == "PARITY-AGENT" && row["name"] == AGENT_NAME)
        || !records
            .iter()
            .any(|row| row["code"] == "PARITY-BROWSER" && row["name"] == BROWSER_NAME)
    {
        return Err(format!("supplier list missed the parity rows: {listed}").into());
    }
    let before_extra = count(db).await?;
    let mut extra = input("PARITY-EXTRA", "Parity extra");
    extra["as_of"] = json!("2026-01-01");
    let unknown = plans
        .submit(
            db,
            &agent_scope,
            &agent,
            &PlannedOperation {
                key: KEY.into(),
                input: extra,
            },
        )
        .await;
    if !matches!(unknown, Err(bilibi_agent_api::Error::InvalidInput(_)))
        || count(db).await? != before_extra
    {
        return Err(format!("unknown field result {unknown:?}").into());
    }
    access.revoke(db, &manager, agent.claims.connection).await?;
    accounts.logout(db, &login.token, &login.csrf).await?;

    let before = count(db).await?;
    let viewer_login = accounts
        .login(
            db,
            "viewer@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let viewer = sessions
        .check(&**db.get().await?, &viewer_login.token)
        .await?;
    let viewer_session = Session {
        sessions: &sessions,
        token: &viewer_login.token,
    };
    let refused = plans
        .submit(
            db,
            &viewer,
            &viewer_session,
            &PlannedOperation {
                key: KEY.into(),
                input: input("PARITY-VIEWER", "Parity viewer"),
            },
        )
        .await;
    accounts
        .logout(db, &viewer_login.token, &viewer_login.csrf)
        .await?;
    let after = count(db).await?;
    // A caller who cannot reach the company is refused by the plan as
    // Backend(Forbidden) before the owner runs; a caller who reaches it and
    // lacks the capability is Forbidden from the owner's recheck.
    let refused_cleanly = matches!(
        refused,
        Err(bilibi_agent_api::Error::Forbidden)
            | Err(bilibi_agent_api::Error::Backend(
                bilibi_database::Error::Forbidden
            ))
    );
    if !refused_cleanly || after != before {
        return Err(format!("viewer result {refused:?}, suppliers {before} then {after}").into());
    }
    println!(
        "parity: browser and agent supplier creates share created history; viewer wrote nothing"
    );
    Ok(())
}
