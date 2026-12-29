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
pub(super) const CONNECTION_NAME: &str = "Supply Chain parity walkthrough";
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

pub(super) struct Agent<'a> {
    pub(super) access: &'a AgentAccess,
    pub(super) claims: AgentClaims,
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

/// Audit of one create, with generated row/party IDs removed and the code and
/// name blanked so two doors can be compared.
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
    if new_values["party_id"].as_i64().is_none_or(|id| id <= 0) {
        return Err(format!("{code} history did not record Core party_id: {new_values}").into());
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
        "SELECT auditable_type, event, old_values, new_values FROM base_audit_mutations WHERE tenant_id=1 AND trace_id=$1 AND auditable_type LIKE 'supply_chain.%' ORDER BY id",
        &[&trace],
    ).await?;
    let action_events = actions(db, &trace).await?;
    if action_events != [KEY, CONFIGURE] {
        return Err(format!(
            "mixed plan did not record the ordered operation actions: {action_events:?}"
        )
        .into());
    }
    let sc_mutations: Vec<(String, String, Value, Value)> = mutations
        .iter()
        .filter_map(|mutation| {
            let kind: String = mutation.get(0);
            kind.starts_with("supply_chain.")
                .then(|| (kind, mutation.get(1), mutation.get(2), mutation.get(3)))
        })
        .collect();
    let has_supplier_mutation = sc_mutations.iter().any(|(kind, event, old, values)| {
        kind == "supply_chain.purchasing.supplier"
            && event == "created"
            && *old == json!({})
            && values["code"] == "PARITY-AGENT"
            && values["name"] == AGENT_NAME
    });
    let has_setting_mutation = sc_mutations.iter().any(|(kind, event, old, values)| {
        kind == "supply_chain.receiving.setting"
            && event == "created"
            && *old == json!({})
            && values["over_receipt_tolerance_percent"] == "7.625"
    });
    if sc_mutations.len() != 2 || !has_supplier_mutation || !has_setting_mutation {
        return Err(format!(
            "mixed plan audit did not record exact supplier and setting mutations: {sc_mutations:?}"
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
    let mut bad_supplier = input("PARITY-FLASH", "Parity flash");
    bad_supplier["email"] = json!("not-an-email");
    bad_supplier["address_line1"] = json!("a".repeat(260));
    let flash_err = pages
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: PAGES,
                event: "save_supplier",
                contract: KEY,
            },
            bad_supplier,
        )
        .await;
    match &flash_err {
        Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
            let record_msg = fields
                .get("record")
                .and_then(|v| v.first())
                .ok_or("browser supplier refusal missing verbatim record sentence")?;
            let email_pos = record_msg
                .find("Email")
                .ok_or("record sentence missing Email error")?;
            let addr_pos = record_msg
                .find("Address line 1")
                .ok_or("record sentence missing Address line 1 error")?;
            if email_pos > addr_pos {
                return Err(format!("browser flash reordered fields: {record_msg}").into());
            }
        }
        other => return Err(format!("unexpected supplier flash error: {other:?}").into()),
    }
    let req_created = plans
        .submit(
            db,
            &agent_scope,
            &agent,
            &PlannedOperation {
                key: "supply_chain.purchasing.request.create".into(),
                input: json!({
                    "company_id": 1,
                    "title": "Parity request",
                    "justification": "Confidential justification",
                    "lines": [{"description": "Item A", "quantity": "1", "unit": "ea"}]
                }),
            },
        )
        .await?;
    let req_id = req_created["result"]["record"]["id"]
        .as_i64()
        .ok_or("missing created request id")?;
    let submit_preview = plans
        .preview(
            db,
            &agent,
            &[PlannedOperation {
                key: "supply_chain.purchasing.request.submit".into(),
                input: json!({"company_id": 1, "request_id": req_id}),
            }],
        )
        .await?;
    let quoted = &submit_preview["results"][0]["preview"]["result"];
    let expected = quoted["expected"]
        .as_str()
        .ok_or("request.submit preview missing expected")?
        .to_owned();
    if quoted["requires_approval"] != false {
        return Err(format!(
            "request.submit preview expected requires_approval=false: {submit_preview}"
        )
        .into());
    }
    let req_submitted = plans
        .submit(
            db,
            &agent_scope,
            &agent,
            &PlannedOperation {
                key: "supply_chain.purchasing.request.submit".into(),
                input: json!({"company_id": 1, "request_id": req_id, "expected": expected}),
            },
        )
        .await?;
    let sub_rec = &req_submitted["result"]["record"];
    if sub_rec["status"] != "approved"
        || sub_rec.get("justification").is_some()
        || sub_rec.get("lines").is_some()
        || sub_rec.get("submitted_by_user_id").is_some()
        || sub_rec["revision"].as_str().is_none()
    {
        return Err(
            format!("request.submit disclosed hidden fields or wrong status: {sub_rec}").into(),
        );
    }
    let req_list = registry
        .read(
            db,
            &agent_scope,
            "supply_chain.purchasing.request.list",
            &json!({"company_id": 1, "status": "approved"}),
        )
        .await?;
    let _req_rev = req_list["result"]["records"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == req_id))
        .and_then(|r| r["revision"].as_str())
        .ok_or("request.list missing revision")?;
    let req_cancelled = plans
        .submit(
            db,
            &agent_scope,
            &agent,
            &PlannedOperation {
                key: "supply_chain.purchasing.request.cancel".into(),
                input: json!({"company_id": 1, "request_id": req_id, "reason": "Parity cleanup"}),
            },
        )
        .await?;
    let cancel_rec = &req_cancelled["result"]["record"];
    if cancel_rec.get("justification").is_some()
        || cancel_rec.get("lines").is_some()
        || cancel_rec.get("submitted_by_user_id").is_some()
    {
        return Err(format!("request.cancel disclosed hidden fields: {cancel_rec}").into());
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
