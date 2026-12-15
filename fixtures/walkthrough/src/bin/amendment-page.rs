//! Prepare amendment browser proof after `./bilibi start` seeded an empty,
//! disposable database. Never install walkthrough users into a real database.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::Error;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, NewSupplier, NewTaxCode, Outcome, Purchasing, SERVICE,
};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_user::{InvitationInput, UserService};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio_postgres::Transaction;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Browser<'a> {
    sessions: &'a Sessions,
    token: &'a str,
}
impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.sessions.hold(tx, self.token).await?,
                credential_binding: format!("amendment-proof:{}", self.token),
            })
        })
    }
}
fn saved<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(record) => Ok(record),
        Outcome::Refused(reason) => Err(reason.text().into()),
        _ => Err("company archived".into()),
    }
}
async fn invited_account(
    db: &mut bilibi_database::Db,
    services: &Services,
    users: &UserService,
    admin: &Scope,
    name: &str,
    email: &str,
) -> Result<i64> {
    let mailer = services.get::<bilibi_mail::Mailer>(bilibi_mail::SERVICE)?;
    let mailbox = mailer
        .dev_mailbox()
        .ok_or("development mailbox unavailable")?;
    let before = mailbox.entries()?.len();
    let invitation = users
        .invite_member(
            db,
            admin,
            &InvitationInput {
                name: name.into(),
                email: email.into(),
                roles: Vec::new(),
                companies: Vec::new(),
            },
        )
        .await?;
    for _ in 0..50 {
        let entries = mailbox.entries()?;
        if entries.len() > before {
            let message = mailbox.read(&entries.first().ok_or("invitation mail missing")?.id)?;
            let token = message
                .lines()
                .find(|line| line.starts_with("http"))
                .and_then(|link| link.rsplit('/').next())
                .filter(|token| token.len() == 64)
                .ok_or("invitation token missing")?;
            let accepted = users
                .accept_new_member_invitation(db, token, "bilibi-dev")
                .await?;
            return (accepted == invitation.user)
                .then_some(accepted)
                .ok_or_else(|| "invitation accepted another account".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("invitation mail did not arrive".into())
}
async fn approved(
    db: &mut bilibi_database::Db,
    p: &Purchasing,
    author: &Scope,
    approver: &Scope,
    company: i64,
    supplier: i64,
    tax: i64,
) -> Result<bilibi_supply_chain_purchasing::Order> {
    let order = saved(
        p.create_order(
            db,
            author,
            company,
            &NewOrder {
                supplier_id: Some(supplier),
                currency_code: "MYR".into(),
                reference: "Amendment proof".into(),
                notes: "Original notes".into(),
                expected_on: "2026-12-01".into(),
                lines: (1..=6)
                    .map(|index| NewOrderLine {
                        description: format!("Proof line {index}"),
                        external_item_ref: format!("ITEM-{index}"),
                        quantity: "2.5".into(),
                        unit: "pcs".into(),
                        unit_price: "3.2".into(),
                        tax_code_id: Some(tax),
                        ..NewOrderLine::default()
                    })
                    .collect(),
                ..NewOrder::default()
            },
        )
        .await?,
    )?;
    saved(p.submit_order(db, author, company, order.id).await?)?;
    saved(
        p.approve_order(db, approver, company, order.id, "Within budget")
            .await?,
    )
}
#[tokio::main]
async fn main() -> Result<()> {
    let url = std::env::var("DATABASE_URL")?;
    // This executable adds accounts and records: require an explicit disposable-DB opt-in.
    if std::env::var("BILIBI_AMENDMENT_PROOF").as_deref() != Ok("disposable") {
        return Err("Set BILIBI_AMENDMENT_PROOF=disposable for the task database".into());
    }
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    services.provide(
        "bootstrap.independent",
        std::sync::Arc::new(pool.independent()),
    )?;
    services.provide(
        "bootstrap.background",
        std::sync::Arc::new(pool.background()),
    )?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let users = services.get::<UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let login = users.login(db, "ai@agent.my", "bilibi-dev").await?;
    let admin = sessions.check(&**db.get().await?, &login.token).await?;
    let company = admin
        .current_company()
        .ok_or("administrator needs a company")?
        .get();
    let approver = invited_account(
        db,
        &services,
        &users,
        &admin,
        "Amendment approver",
        "amendment-approver@example.test",
    )
    .await?;
    let role: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM roles WHERE tenant_id=$1 AND code='core_admin'",
            &[&admin.tenant()],
        )
        .await?
        .get(0);
    services
        .get::<Grants>("base/authz.grants")?
        .assign_role(db, &admin, approver, role, true)
        .await?;
    let second = users
        .login(db, "amendment-approver@example.test", "bilibi-dev")
        .await?;
    let approver = sessions.check(&**db.get().await?, &second.token).await?;
    let p = services.get::<Purchasing>(SERVICE)?;
    let supplier = saved(
        p.create_supplier(
            db,
            &admin,
            company,
            &NewSupplier {
                code: "AMEND-PROOF".into(),
                name: "Amendment proof supplier".into(),
                ..NewSupplier::default()
            },
        )
        .await?,
    )?;
    let tax = saved(
        p.create_tax_code(
            db,
            &admin,
            company,
            &NewTaxCode {
                code: "AMEND-TAX".into(),
                name: "Proof tax".into(),
                rate: "10".into(),
                ..NewTaxCode::default()
            },
        )
        .await?,
    )?;
    let browser_order = approved(db, &p, &admin, &approver, company, supplier.id, tax.id).await?;
    println!(
        "Browser order: /supply-chain/purchase-orders/{}; lines={} status={:?}",
        browser_order.id,
        browser_order.lines.len(),
        browser_order.status
    );
    let agent_order = approved(db, &p, &admin, &approver, company, supplier.id, tax.id).await?;
    let key = "supply_chain.purchasing.order.amend";
    let op = PlannedOperation {
        key: key.into(),
        input: json!({"company_id":company,"order_id":agent_order.id,"expected_amendment_count":0,"reason":"Agent header proof","notes":"Agent reviewed notes","lines":agent_order.lines.iter().map(|line| json!({"description":line.description,"external_item_ref":line.external_item_ref,"quantity":line.quantity.to_string(),"unit":line.unit,"unit_price":line.unit_price.to_string(),"tax_code_id":line.tax_code_id})).collect::<Vec<_>>()}),
    };
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    if registry.read(db, &admin, key, &op.input).await.is_ok() {
        return Err("direct agent write unexpectedly succeeded".into());
    }
    println!("Agent direct write refused");
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let authority = Browser {
        sessions: &sessions,
        token: &login.token,
    };
    let ops = [op];
    let preview = plans.preview(db, &authority, &ops).await?;
    if preview["valid"] != true {
        return Err("agent preview refused".into());
    }
    let before = p
        .get_order(db, &admin, company, agent_order.id)
        .await?
        .ok_or(Error::NotFound)?;
    if before.amendment_count != 0 {
        return Err("preview wrote an amendment".into());
    }
    let result = plans.commit(db, &admin, &authority, &ops).await?;
    println!("Agent commit results={}", result["results"]);
    if plans.commit(db, &admin, &authority, &ops).await.is_ok() {
        return Err("agent replay unexpectedly succeeded".into());
    }
    let after = p
        .get_order(db, &admin, company, agent_order.id)
        .await?
        .ok_or(Error::NotFound)?;
    if after.amendment_count != 1
        || after.notes.as_deref() != Some("Agent reviewed notes")
        || after.lines.len() != 6
    {
        return Err("agent amendment result mismatch".into());
    }
    println!(
        "Agent preview wrote nothing; commit retained six lines and recorded one amendment; replay refused"
    );
    Ok(())
}
