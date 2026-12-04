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
                    ..NewOrder::default()
                },
            )
            .await?,
    )?;
    saved(purchasing.submit_order(db, &manager, 1, draft.id).await?)?;
    let approver_login = accounts
        .login(
            db,
            "admin@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let approver = sessions
        .check(&**db.get().await?, &approver_login.token)
        .await?;
    let approval_browser = Browser {
        sessions: &sessions,
        token: &approver_login.token,
    };
    let order_revision = async |db: &mut Db, scope: &Scope, status: &str| -> Result<Value> {
        let listed = registry
            .read(
                db,
                scope,
                "supply_chain.purchasing.order.list",
                &json!({"company_id": 1, "status": status}),
            )
            .await?;
        let row = listed["result"]["records"]
            .as_array()
            .ok_or("order list missing")?
            .iter()
            .find(|row| row["id"] == draft.id)
            .ok_or("order missing from status list")?;
        Ok(row["revision"].clone())
    };
    let approval = async |db: &mut Db| -> Result<PlannedOperation> {
        Ok(PlannedOperation {
            key: "supply_chain.purchasing.order.approve".into(),
            input: json!({"company_id": 1, "order_id": draft.id, "expected_revision": order_revision(db, &approver, "submitted").await?, "reason": "Within budget"}),
        })
    };
    let old = [approval(db).await?];
    let reviewed = preview(db, &plans, &approval_browser, &old).await?;
    if reviewed["valid"] != true {
        return Err(format!("approval did not preview: {reviewed}").into());
    }
    saved(
        purchasing
            .return_order(db, admin, 1, draft.id, "Review submission again")
            .await?,
    )?;
    saved(purchasing.submit_order(db, &manager, 1, draft.id).await?)?;
    let stale = plans.commit(db, &approver, &approval_browser, &old).await;
    let resubmitted = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if stale.is_ok() || resubmitted.status != bilibi_supply_chain_purchasing::OrderStatus::Submitted
    {
        return Err("stale approval changed the new submission".into());
    }
    let fresh = approval(db).await?;
    plans
        .submit(db, &approver, &approval_browser, &fresh)
        .await?;
    accounts
        .logout(db, &approver_login.token, &approver_login.csrf)
        .await?;

    let operation = |count, quantity: &str, notes: &str| PlannedOperation {
        key: KEY.into(),
        input: json!({"company_id":1,"order_id":draft.id,"expected_amendment_count":count,"reason":" Delivery arrangements ","notes":notes,
            "lines":[{"description":" Bracket ","quantity":quantity,"unit":"pcs","unit_price":"3.2000","tax_code_id":tax.id}]}),
    };
    let send_order = async |db: &mut Db| -> Result<PlannedOperation> {
        Ok(PlannedOperation {
            key: "supply_chain.purchasing.order.send".into(),
            input: json!({"company_id": 1, "order_id": draft.id, "expected_revision": order_revision(db, &manager, "approved").await?}),
        })
    };
    let reviewed_send = [send_order(db).await?];
    let send_preview = preview(db, &plans, &browser, &reviewed_send).await?;
    if send_preview["valid"] != true {
        return Err(format!("send did not preview: {send_preview}").into());
    }
    let ops = [operation(0, "2.5000", " Bay 3 ")];
    let review = preview(db, &plans, &browser, &ops).await?;
    if review["valid"] != true {
        return Err(format!("header amendment did not preview: {review}").into());
    }
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let denied_review = preview(db, &plans, &browser, &ops).await?;
    let denied_commit = plans.commit(db, &manager, &browser, &ops).await;
    grants
        .set_direct(db, admin, manager.user(), VIEW, None)
        .await?;
    let unchanged = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if denied_review["valid"] != false
        || denied_commit.is_ok()
        || unchanged.amendment_count != 0
        || unchanged.notes != draft.notes
        || unchanged.lines[0].id != draft.lines[0].id
    {
        return Err("amendment without Purchasing view was not refused cleanly".into());
    }
    println!(
        "H7 direct write: {:?}",
        registry.read(db, &manager, KEY, &ops[0].input).await
    );
    let committed = plans.commit(db, &manager, &browser, &ops).await?;
    let body = &committed["results"][0]["result"]["result"]["record"];
    if body["amendment_count"] != 1 || body["notes"] != "Bay 3" {
        return Err(format!("header amendment returned {body}").into());
    }
    let stale_send = plans.commit(db, &manager, &browser, &reviewed_send).await;
    let unchanged = purchasing
        .get_order(db, &manager, 1, draft.id)
        .await?
        .ok_or("order missing")?;
    if stale_send.is_ok()
        || unchanged.status != bilibi_supply_chain_purchasing::OrderStatus::Approved
    {
        return Err("stale send changed the amended order".into());
    }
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
    let send = send_order(db).await?;
    let sent = plans.submit(db, &manager, &browser, &send).await?;
    if sent["result"]["record"]["status"] != "sent" {
        return Err(format!("reviewed send did not mark the order sent: {sent}").into());
    }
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
