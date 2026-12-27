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
use bilibi_supply_chain_purchasing::OrderStatus;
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
        assert!(mail["body"].as_str().unwrap().contains("28.50"));
        ops[0].input["expected"] = mail["expected"].clone();
    }
    assert_eq!(mailbox_count()?, before);
    let queued = plans.commit(db, &scope, &agent, &ops).await?;
    assert_eq!(
        queued["results"][0]["result"]["result"]["record"]["email_status"],
        "Queued"
    );
    assert!(plans.commit(db, &scope, &agent, &ops).await.is_err());
    assert_eq!(mailbox_count()?, before);
    let executor = Executor::from_services(services, &ctx.pool, Config::default())?;
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(executor.run(rx));
    for _ in 0..100 {
        if purchasing
            .get_order(db, manager, COMPANY, order.id)
            .await?
            .unwrap()
            .status
            == OrderStatus::Sent
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    stop.send(true)?;
    task.await??;
    assert_eq!(
        purchasing
            .get_order(db, manager, COMPANY, order.id)
            .await?
            .unwrap()
            .status,
        OrderStatus::Sent
    );
    let entries = mailbox.entries()?;
    let limits = mailer.parse_limits(db).await?;
    let mut matched = 0;
    for entry in entries {
        let raw = mailbox.read(&entry.id)?;
        let mail = bilibi_mail::parse(raw.as_bytes(), &limits)?;
        if mail.to.iter().any(|a| a.email == "orders@example.test")
            && mail
                .text
                .as_deref()
                .is_some_and(|body| body.contains("Door hinges"))
        {
            assert_eq!(mail.to.len(), 1);
            assert!(!mail.text.unwrap().contains("Internal margin"));
            matched += 1;
        }
    }
    assert_eq!(matched, 1);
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
