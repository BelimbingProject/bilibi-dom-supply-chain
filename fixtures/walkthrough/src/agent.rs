//! H7 running-service specimen on disposable walkthrough data. Real sessions,
//! registry, dry runs, facades and audit; never prints credentials.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, Outcome, Purchasing, TaxCodeChanges, MANAGE_ORDERS, VIEW,
};
use bilibi_tenancy::{ProofFuture, Scope};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const KEY: &str = "supply_chain.purchasing.order.amend";

struct Browser<'a> {
    sessions: &'a Sessions,
    token: &'a str,
}
impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.sessions.hold(tx, self.token).await?,
                credential_binding: format!("browser:{}", self.token),
            })
        })
    }
}
fn saved<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(record) => Ok(record),
        other => Err(format!(
            "expected saved record, got {}",
            match other {
                Outcome::Refused(reason) => reason.text(),
                _ => "company archived".into(),
            }
        )
        .into()),
    }
}
async fn preview(
    db: &mut bilibi_database::Db,
    plans: &Plans,
    browser: &Browser<'_>,
    operations: &[PlannedOperation],
) -> Result<Value> {
    let plan = plans.preview(db, browser, operations).await?;
    println!("H7 review: {plan}");
    Ok(plan)
}
async fn state(db: &Db, id: i64) -> Result<()> {
    let row = db.get().await?.query_one(
        "SELECT status,amendment_count,notes,(SELECT count(*) FROM supply_chain_purchasing_order_lines WHERE order_id=o.id AND superseded_by_amendment_id IS NULL),(SELECT count(*) FROM supply_chain_purchasing_order_amendments WHERE order_id=o.id),(SELECT count(*) FROM base_audit_mutations WHERE auditable_type='supply_chain.purchasing.order_amendment' AND tenant_id=1) FROM supply_chain_purchasing_orders o WHERE tenant_id=1 AND company_id=1 AND id=$1", &[&id],
    ).await?;
    println!(
        "H7 state: status={} count={} notes={:?} current_lines={} amendments={} tenant_amendment_audits={}",
        row.get::<_, String>(0),
        row.get::<_, i32>(1),
        row.get::<_, Option<String>>(2),
        row.get::<_, i64>(3),
        row.get::<_, i64>(4),
        row.get::<_, i64>(5)
    );
    Ok(())
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    purchasing: &Purchasing,
    admin: &Scope,
) -> Result<()> {
    let accounts = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let login = accounts
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let browser = Browser {
        sessions: &sessions,
        token: &login.token,
    };
    let manager = sessions.check(&**db.get().await?, &login.token).await?;
    let supplier = purchasing
        .list_suppliers(db, &manager, 1, true)
        .await?
        .remove(0);
    let tax = purchasing
        .list_tax_codes(db, &manager, 1, true)
        .await?
        .into_iter()
        .find(|tax| tax.code == "SST-10")
        .ok_or("missing tax code")?;
    let draft = saved(
        purchasing
            .create_order(
                db,
                &manager,
                1,
                &NewOrder {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    reference: "H7".into(),
                    expected_on: "2026-12-01".into(),
                    notes: "Keep this unless supplied".into(),
                    lines: vec![NewOrderLine {
                        description: "Bracket".into(),
                        quantity: "2.5".into(),
                        unit: "pcs".into(),
                        unit_price: "3.2".into(),
                        tax_code_id: Some(tax.id),
                        ..NewOrderLine::default()
                    }],
                },
            )
            .await?,
    )?;
    saved(purchasing.submit_order(db, &manager, 1, draft.id).await?)?;
    saved(
        purchasing
            .approve_order(db, admin, 1, draft.id, "Within budget")
            .await?,
    )?;
    let operation = |count, quantity: &str, notes: &str| PlannedOperation {
        key: KEY.into(),
        input: json!({"company_id":1,"order_id":draft.id,"expected_amendment_count":count,"reason":" Delivery arrangements ","notes":notes,
            "lines":[{"description":" Bracket ","quantity":quantity,"unit":"pcs","unit_price":"3.2000","tax_code_id":tax.id}]}),
    };
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    println!(
        "H7 manage without view: {:?}",
        purchasing.get_order(db, &manager, 1, draft.id).await.err()
    );
    let ops = [operation(0, "2.5000", " Bay 3 ")];
    println!(
        "H7 direct write: {:?}",
        registry.read(db, &manager, KEY, &ops[0].input).await
    );
    state(db, draft.id).await?;
    let review = preview(db, &plans, &browser, &ops).await?;
    let shown = &review["results"][0]["preview"]["result"];
    if shown.get("before").is_some()
        || shown.get("after").is_some()
        || shown.to_string().contains("unit_price")
    {
        return Err(format!("manage without view showed the order: {shown}").into());
    }
    state(db, draft.id).await?;
    let committed = plans.commit(db, &manager, &browser, &ops).await?;
    let body = &committed["results"][0]["result"]["result"];
    if body.get("record").is_some() || body["outcome"] != "saved" {
        return Err(format!("manage without view returned the order: {body}").into());
    }
    println!("H7 header-only commit withheld the order");
    println!(
        "H7 replay: {:?}",
        plans.commit(db, &manager, &browser, &ops).await
    );
    state(db, draft.id).await?;

    let pair = [operation(1, "2.5", "First"), operation(1, "2.5", "Second")];
    let _review = preview(db, &plans, &browser, &pair).await?;
    println!(
        "H7 duplicate-order atomic rollback: {:?}",
        plans.commit(db, &manager, &browser, &pair).await
    );
    state(db, draft.id).await?;

    grants
        .set_direct(db, admin, manager.user(), VIEW, None)
        .await?;
    let ops = [operation(1, "2.5", "New tax review")];
    let old_review = preview(db, &plans, &browser, &ops).await?;
    saved(
        purchasing
            .update_tax_code(
                db,
                &manager,
                1,
                tax.id,
                &TaxCodeChanges {
                    rate: Some("9".into()),
                    ..TaxCodeChanges::default()
                },
            )
            .await?,
    )?;
    let new_review = preview(db, &plans, &browser, &ops).await?;
    if new_review["valid"] != true || old_review["results"] == new_review["results"] {
        return Err("the changed tax rate must change the price in the review".into());
    }
    println!("H7 the new tax rate changes the reviewed price");
    saved(
        purchasing
            .update_tax_code(
                db,
                &manager,
                1,
                tax.id,
                &TaxCodeChanges {
                    rate: Some(tax.rate.to_string()),
                    ..TaxCodeChanges::default()
                },
            )
            .await?,
    )?;

    let ops = [operation(1, "2.5", "Permission check")];
    let _review = preview(db, &plans, &browser, &ops).await?;
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            MANAGE_ORDERS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    println!(
        "H7 permission revoked after preview: {:?}",
        plans.commit(db, &manager, &browser, &ops).await
    );
    grants
        .set_direct(db, admin, manager.user(), MANAGE_ORDERS, None)
        .await?;
    for mut op in [
        operation(1, "0", "Invalid quantity"),
        operation(1, "1.23456", "Invalid scale"),
    ] {
        op.input["reason"] = json!("");
        preview(db, &plans, &browser, &[op]).await?;
    }
    let mut empty = operation(1, "2.5", "No lines");
    empty.input["lines"] = json!([]);
    preview(db, &plans, &browser, &[empty]).await?;

    let ops = [operation(1, "3.5", "Changed quantity")];
    let _review = preview(db, &plans, &browser, &ops).await?;
    println!(
        "H7 changed-line commit: {:?}",
        plans.commit(db, &manager, &browser, &ops).await?
    );
    println!(
        "H7 own approval: {:?}",
        purchasing
            .approve_order(db, &manager, 1, draft.id, "")
            .await?
    );
    saved(
        purchasing
            .approve_order(db, admin, 1, draft.id, "Reapproved")
            .await?,
    )?;
    saved(purchasing.send_order(db, &manager, 1, draft.id).await?)?;
    let ops = [operation(2, "3.5000", "Sent order header")];
    let _review = preview(db, &plans, &browser, &ops).await?;
    println!(
        "H7 sent header-only commit: {:?}",
        plans.commit(db, &manager, &browser, &ops).await?
    );
    state(db, draft.id).await?;
    accounts.logout(db, &login.token, &login.csrf).await?;
    println!("H7 walkthrough complete; credentials removed, disposable evidence retained.");
    Ok(())
}
