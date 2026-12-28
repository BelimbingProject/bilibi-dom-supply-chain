//! Real AI Connect identity and Queue, restricted to the development mailbox.
use crate::parity::{Agent, CONNECTION_NAME};
use crate::{
    bootstrap, supplier, NewOrder, NewOrderLine, Outcome, Purchasing, SupplierChanges, COMPANY,
    SERVICE,
};
use bilibi_agent_api::{
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_base::queue::{Config, Executor};
use bilibi_core::agent::{AgentAccess, Decision, CLIENT_ID};
use bilibi_database::Db;
use bilibi_supply_chain_purchasing::{OrderAmendment, OrderStatus, Refusal};
use serde_json::json;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn saved<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        Outcome::Refused(reason) => Err(reason.text().into()),
        Outcome::CompanyArchived => Err("archived".into()),
    }
}

/// Runs the real Queue until `done`, or for ten seconds.
async fn work(
    ctx: &crate::WalkthroughContext,
    db: &mut Db,
    done: impl AsyncFn(&mut Db) -> Result<bool>,
) -> Result<()> {
    let executor = Executor::from_services(&ctx.services, &ctx.pool, Config::default())?;
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(executor.run(rx));
    for _ in 0..100 {
        if done(db).await? {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    stop.send(true)?;
    task.await??;
    Ok(())
}

pub async fn run(url: &str) -> Result<()> {
    let ctx = bootstrap(url).await?;
    let db = &mut ctx.pool.open();
    let services = &ctx.services;
    let accounts = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = services.get::<bilibi_session::Sessions>("base/session.sessions")?;
    let login = accounts
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let manager = &sessions.check(&**db.get().await?, &login.token).await?;
    let mailer = services.get::<bilibi_mail::Mailer>(bilibi_mail::SERVICE)?;
    let mailbox = mailer
        .dev_mailbox()
        .ok_or("Use only a development mailbox")?;
    mailer.ready(db).await?;
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let access = services.get::<AgentAccess>("core/agent.grants")?;
    let device = access.start_device(db, CLIENT_ID, CONNECTION_NAME).await?;
    access
        .decide(db, manager, &device.user_code, Decision::Approve)
        .await?;
    tokio::time::sleep(Duration::from_secs(device.interval.try_into()?)).await;
    let tokens = access.exchange(db, CLIENT_ID, &device.device_code).await?;
    let claims = access.authenticate(db, &tokens.access_token, None).await?;
    let scope = access.seal(db, &claims, CONNECTION_NAME, None).await?;
    let agent = Agent {
        access: &access,
        claims,
    };
    let vendor = saved(
        purchasing
            .create_supplier(db, manager, COMPANY, &supplier("BRASS", "Brass Works"))
            .await?,
    )?;
    let input = NewOrder {
        supplier_id: Some(vendor.id),
        currency_code: "MYR".into(),
        notes: "Internal margin".into(),
        lines: vec![NewOrderLine {
            description: "Door hinges".into(),
            quantity: "4".into(),
            unit: "pairs".into(),
            unit_price: "7.125".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let order = saved(
        purchasing
            .create_order(db, manager, COMPANY, &input)
            .await?,
    )?;
    let order = saved(
        purchasing
            .submit_order(db, manager, COMPANY, order.id)
            .await?,
    )?;
    let detail = registry
        .read(
            db,
            &scope,
            "supply_chain.purchasing.order.get",
            &json!({"company_id":COMPANY,"order_id":order.id}),
        )
        .await?;
    let mut ops = [PlannedOperation {
        key: "supply_chain.purchasing.order.email".into(),
        input: json!({"company_id":COMPANY,"order_id":order.id,"expected_revision":detail["result"]["record"]["revision"]}),
    }];
    assert_eq!(plans.preview(db, &agent, &ops).await?["valid"], false);
    let mailbox_count = || -> Result<usize> {
        Ok(if mailbox.dir().exists() {
            mailbox.entries()?.len()
        } else {
            0
        })
    };
    let before = mailbox_count()?;
    assert_eq!(before, 0, "Use an empty development mailbox");
    for address in ["old@example.test", "orders@example.test"] {
        saved(
            purchasing
                .update_supplier(
                    db,
                    manager,
                    COMPANY,
                    vendor.id,
                    &SupplierChanges {
                        email: Some(address.into()),
                        ..Default::default()
                    },
                )
                .await?,
        )?;
        if ops[0].input.get("expected").is_some() {
            assert!(plans.commit(db, &scope, &agent, &ops).await.is_err());
            ops[0].input.as_object_mut().unwrap().remove("expected");
        }
        let review = plans.preview(db, &agent, &ops).await?;
        assert_eq!(review["valid"], true, "{review}");
        let mail = &review["results"][0]["preview"]["result"];
        assert_eq!(mail["to"], address);
        // Replies reach the person who sends the order, not a no-reply sender.
        assert_eq!(mail["reply_to"], "manager@example.test");
        assert!(mail["body"].as_str().unwrap().contains("28.50"));
        ops[0].input["expected"] = mail["expected"].clone();
    }
    assert_eq!(mailbox_count()?, before);
    let queued = plans.commit(db, &scope, &agent, &ops).await?;
    assert_eq!(
        queued["results"][0]["result"]["result"]["record"]["email_status"],
        "Being sent"
    );
    assert!(plans.commit(db, &scope, &agent, &ops).await.is_err());
    // A duplicate order: marking it sent by hand is refused in the review too.
    let by_hand = [PlannedOperation {
        key: "supply_chain.purchasing.order.send".into(),
        input: json!({"company_id":COMPANY,"order_id":order.id,"expected_revision":ops[0].input["expected_revision"]}),
    }];
    assert_eq!(plans.preview(db, &agent, &by_hand).await?["valid"], false);

    // The worker stopped after handing the email over: nobody knows whether
    // the supplier has it. Until its job ends the order stays as reviewed.
    db.get()
        .await?
        .execute(
            "UPDATE supply_chain_purchasing_order_emails SET attempted=true WHERE order_id=$1",
            &[&order.id],
        )
        .await?;
    let refused = |outcome: Outcome<_>| matches!(outcome, Outcome::Refused(Refusal::EmailPending));
    assert!(refused(
        purchasing
            .cancel_order(db, manager, COMPANY, order.id, "No longer needed")
            .await?
    ));
    let amendment = OrderAmendment {
        reason: "More hinges".into(),
        lines: input.lines.clone(),
        ..Default::default()
    };
    assert!(refused(
        purchasing
            .amend_order(db, manager, COMPANY, order.id, &amendment)
            .await?
    ));
    let moved = SupplierChanges {
        email: Some("elsewhere@example.test".into()),
        ..Default::default()
    };
    assert!(matches!(
        purchasing
            .update_supplier(db, manager, COMPANY, vendor.id, &moved)
            .await?,
        Outcome::Refused(Refusal::EmailPending)
    ));
    let get = json!({"company_id":COMPANY,"order_id":order.id});
    let key = "supply_chain.purchasing.order.get";
    work(&ctx, db, async |db| {
        let found = registry.read(db, &scope, key, &get).await?;
        Ok(found["result"]["record"]["email_status"] != "Being sent")
    })
    .await?;
    // No second copy by itself; the buyer decides, and is told why to check.
    assert_eq!(mailbox_count()?, before);
    let found = registry.read(db, &scope, key, &get).await?;
    let warning = "An email was already tried, so check with the supplier before sending again.";
    assert_eq!(found["result"]["record"]["email_status"], warning);
    assert_eq!(found["result"]["record"]["status"], "approved");
    ops[0].input.as_object_mut().unwrap().remove("expected");
    let review = plans.preview(db, &agent, &ops).await?;
    let mail = &review["results"][0]["preview"]["result"];
    assert_eq!(mail["warning"], warning);
    ops[0].input["expected"] = mail["expected"].clone();
    plans.commit(db, &scope, &agent, &ops).await?;
    assert_eq!(mailbox_count()?, before);
    work(&ctx, db, async |db| {
        let found = purchasing.get_order(db, manager, COMPANY, order.id).await?;
        Ok(found.unwrap().status == OrderStatus::Sent)
    })
    .await?;
    let sent = purchasing
        .get_order(db, manager, COMPANY, order.id)
        .await?
        .unwrap();
    assert_eq!(sent.status, OrderStatus::Sent);
    // The mailbox started empty, so every message in it is one we sent.
    let [entry] = &mailbox.entries()?[..] else {
        return Err("the supplier must get exactly one email".into());
    };
    let limits = mailer.parse_limits(db).await?;
    let mail = bilibi_mail::parse(mailbox.read(&entry.id)?.as_bytes(), &limits)?;
    let to: Vec<_> = mail.to.iter().map(|a| a.email.as_str()).collect();
    assert_eq!(to, ["orders@example.test"]);
    let reply: Vec<_> = mail.reply_to.iter().map(|a| a.email.as_str()).collect();
    assert_eq!(reply, ["manager@example.test"]);
    assert!(mail.cc.is_empty());
    let body = mail.text.unwrap_or_default();
    assert!(body.contains("Door hinges") && !body.contains("Internal margin"));
    println!("AI Connect approved one order email, Queue delivered one copy and Purchasing recorded Sent.");
    for _ in 0..2 {
        let draft = saved(
            purchasing
                .create_order(db, manager, COMPANY, &input)
                .await?,
        )?;
        let ready = saved(
            purchasing
                .submit_order(db, manager, COMPANY, draft.id)
                .await?,
        )?;
        println!(
            "Approved for page review: /supply-chain/purchase-orders/{}",
            ready.id
        );
    }
    Ok(())
}
