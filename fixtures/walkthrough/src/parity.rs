//! One supplier create through the page contract and the same operation
//! through the plan service, then a caller without the capability.
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_tenancy::ProofFuture;
use serde_json::{json, Value};
use tokio_postgres::Transaction;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const KEY: &str = "supply_chain.purchasing.supplier.create";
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

fn input(code: &str, name: &str) -> Value {
    json!({"company_id": 1, "code": code, "name": name, "active": true})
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
async fn history(db: &Db, code: &str) -> Result<(String, Value)> {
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
    let object = new_values.as_object_mut().ok_or("audit new_values")?;
    object.remove("id");
    object.insert("code".into(), json!(""));
    object.insert("name".into(), json!(""));
    let wrote = db
        .get()
        .await?
        .query(
            "SELECT event FROM base_audit_actions WHERE tenant_id=1 AND trace_id=$1 AND event=$2",
            &[&trace, &KEY],
        )
        .await?;
    if wrote.is_empty() {
        return Err(format!("{code} has no {KEY} action in its history").into());
    }
    Ok((event, new_values))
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
    let session = Session {
        sessions: &sessions,
        token: &login.token,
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
            input("PARITY-BROWSER", "Parity browser"),
        )
        .await?;
    let agent = plans
        .submit(
            db,
            &manager,
            &session,
            &PlannedOperation {
                key: KEY.into(),
                input: input("PARITY-AGENT", "Parity agent"),
            },
        )
        .await?;
    if browser["result"]["record"]["code"] != "PARITY-BROWSER"
        || agent["result"]["record"]["code"] != "PARITY-AGENT"
        || browser["result"]["record"]["active"] != true
        || agent["result"]["record"]["active"] != true
    {
        return Err(format!("envelopes {browser} {agent}").into());
    }
    let browser_history = history(db, "PARITY-BROWSER").await?;
    let agent_history = history(db, "PARITY-AGENT").await?;
    if browser_history != agent_history {
        return Err(format!("history differed: {browser_history:?} {agent_history:?}").into());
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
    if !records.iter().any(|row| row["code"] == "PARITY-AGENT")
        || !records.iter().any(|row| row["code"] == "PARITY-BROWSER")
    {
        return Err(format!("supplier list missed the parity rows: {listed}").into());
    }
    let before_extra = count(db).await?;
    let mut extra = input("PARITY-EXTRA", "Parity extra");
    extra["as_of"] = json!("2026-01-01");
    let unknown = plans
        .submit(
            db,
            &manager,
            &session,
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
