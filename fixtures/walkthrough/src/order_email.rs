//! Real AI Connect identity and Queue, restricted to the development mailbox.
use crate::agent::{commit_review, Browser};
use crate::parity::{Agent, CONNECTION_NAME};
use crate::{
    bootstrap, supplier, NewOrder, NewOrderLine, Outcome, Purchasing, SupplierChanges, ADMIN,
    COMPANY, MANAGER, SERVICE,
};
use bilibi_agent_api::{
    mcp,
    plans::{PlannedOperation, Plans},
    Registry, Reviews,
};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_base::queue::{Config, Executor};
use bilibi_core::agent::{AgentAccess, Decision, CLIENT_ID};
use bilibi_database::Db;
use bilibi_supply_chain_purchasing::{OrderAmendment, OrderStatus, Refusal, MANAGE_ORDERS, VIEW};
use serde_json::{json, Value};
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
        reference: "Q-124".into(),
        deliver_to: "Bay 3, North Road".into(),
        lines: vec![NewOrderLine {
            description: "Door hinges".into(),
            external_item_ref: "HINGE-8".into(),
            requested_on: Some("2027-01-02".into()),
            confirmed_on: Some("2027-01-03".into()),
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
    let ops = [PlannedOperation {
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
    let step_up = services.get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?;
    let reviews = services.get::<Reviews>("base/agent_api.reviews")?;
    let card = async |db: &mut Db, name: &str, arguments: Value| {
        let session = mcp::Session {
            scope: &scope,
            authority: &agent,
            step_up: &step_up,
            reviews: &reviews,
            chat: None,
        };
        mcp::card_call(db, &registry, &plans, session, name, arguments).await
    };
    let preview_card = async |db: &mut Db| -> Result<(Value, Value)> {
        let opened = card(
            db,
            "review_entries",
            json!({"key": ops[0].key, "entries": [ops[0].input]}),
        )
        .await?;
        assert_eq!(opened["isError"], false);
        let draft = &opened["structuredContent"];
        assert!(draft["operation"]["input"]["properties"]
            .get("expected")
            .is_none());
        let mut batch =
            json!({"operations": ops, "review_id":draft["review_id"], "review_rows":[0]});
        let preview = card(db, "plan", batch.clone()).await?;
        assert_eq!(preview["structuredContent"]["valid"], true);
        let check = &preview["structuredContent"]["submission"]["check"];
        assert!(check.is_string());
        batch["review_check"] = check.clone();
        Ok((
            batch,
            preview["structuredContent"]["results"][0]["preview"]["result"].clone(),
        ))
    };
    let mut previous = None;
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
        if let Some((review, batch)) = previous.take() {
            // The recipient changed without changing the order revision.
            assert!(commit_review(db, &plans, &scope, &agent, &ops, &review)
                .await
                .is_err());
            let refused = card(db, "commit", batch).await?;
            assert_eq!(refused["isError"], true);
            assert_eq!(refused["structuredContent"]["committed"], false);
        }
        let review = plans.preview_for_door(db, &agent, &ops).await?;
        assert_eq!(review["valid"], true, "{review}");
        let mail = &review["results"][0]["preview"]["result"];
        assert_eq!(mail["to"], address);
        // Replies reach the person who sends the order, not a no-reply sender.
        assert_eq!(mail["reply_to"], "manager@example.test");
        assert!(mail["reply_to_name"]
            .as_str()
            .is_some_and(|n| !n.is_empty()));
        let body = mail["body"].as_str().unwrap();
        for fact in [
            "28.50",
            "Q-124",
            "Bay 3, North Road",
            "HINGE-8",
            "2027-01-02",
            "2027-01-03",
        ] {
            assert!(body.contains(fact), "Missing {fact}");
        }
        assert!(!body.contains("Internal margin"));
        let (batch, preview) = preview_card(db).await?;
        assert_eq!(preview["to"], address);
        previous = Some((review, batch));
    }
    // Changing the Reply-To display name must invalidate the reviewed preview.
    let (user_name, person_name): (Option<String>, Option<String>) = {
        let client = db.get().await?;
        let row = client
            .query_one(
                "SELECT u.name, p.name FROM users u \
                 LEFT JOIN persons p ON p.id = u.person_id AND p.tenant_id = u.tenant_id \
                 WHERE u.id = $1",
                &[&MANAGER],
            )
            .await?;
        (row.get(0), row.get(1))
    };
    {
        let client = db.get().await?;
        client
            .execute(
                "UPDATE users SET name=$2 WHERE id=$1",
                &[&MANAGER, &"Renamed Buyer"],
            )
            .await?;
        if person_name.is_some() {
            client
                .execute(
                    "UPDATE persons SET name=$2 WHERE id=(SELECT person_id FROM users WHERE id=$1)",
                    &[&MANAGER, &"Renamed Buyer"],
                )
                .await?;
        }
    }
    let (review, batch) = previous.unwrap();
    assert!(commit_review(db, &plans, &scope, &agent, &ops, &review)
        .await
        .is_err());
    assert_eq!(card(db, "commit", batch).await?["isError"], true);
    let renamed_review = plans.preview(db, &agent, &ops).await?;
    assert_eq!(
        renamed_review["results"][0]["preview"]["result"]["reply_to_name"],
        "Renamed Buyer"
    );
    {
        let client = db.get().await?;
        client
            .execute(
                "UPDATE users SET name=$2 WHERE id=$1",
                &[&MANAGER, &user_name],
            )
            .await?;
        if let Some(name) = &person_name {
            client
                .execute(
                    "UPDATE persons SET name=$2 WHERE id=(SELECT person_id FROM users WHERE id=$1)",
                    &[&MANAGER, name],
                )
                .await?;
        }
    }
    let restored_review = plans.preview_for_door(db, &agent, &ops).await?;
    let original_name = restored_review["results"][0]["preview"]["result"]["reply_to_name"]
        .as_str()
        .ok_or("missing reply_to_name")?
        .to_owned();
    assert_eq!(mailbox_count()?, before);
    let queued = commit_review(db, &plans, &scope, &agent, &ops, &restored_review).await?;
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
    let (batch, mail) = preview_card(db).await?;
    assert_eq!(mail["warning"], warning);
    assert_eq!(card(db, "commit", batch).await?["isError"], false);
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

    // A sender with only an internal `.invalid` sign-in email falls back to
    // the order creator only while the creator still holds a desk and
    // Purchasing order access at the order company.
    let fallback_draft = saved(
        purchasing
            .create_order(db, manager, COMPANY, &input)
            .await?,
    )?;
    let fallback_order = saved(
        purchasing
            .submit_order(db, manager, COMPANY, fallback_draft.id)
            .await?,
    )?;
    let fallback_detail = registry
        .read(
            db,
            &scope,
            "supply_chain.purchasing.order.get",
            &json!({"company_id":COMPANY,"order_id":fallback_order.id}),
        )
        .await?;
    let mut fallback_ops = [PlannedOperation {
        key: "supply_chain.purchasing.order.email".into(),
        input: json!({
            "company_id": COMPANY,
            "order_id": fallback_order.id,
            "expected_revision": fallback_detail["result"]["record"]["revision"],
        }),
    }];
    let admin_login = accounts
        .login(
            db,
            "admin@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let admin_scope = sessions
        .check(&**db.get().await?, &admin_login.token)
        .await?;
    let admin_browser = Browser {
        sessions: &sessions,
        token: &admin_login.token,
    };
    db.get()
        .await?
        .execute(
            "UPDATE user_identities SET email=$2 WHERE id=(SELECT identity_id FROM users WHERE id=$1)",
            &[&ADMIN, &"desk@company.invalid"],
        )
        .await?;
    let grants = services.get::<Grants>("base/authz.grants")?;

    let with_access = plans.preview(db, &admin_browser, &fallback_ops).await?;
    assert_eq!(with_access["valid"], true, "{with_access}");
    let with_access_mail = &with_access["results"][0]["preview"]["result"];
    assert_eq!(with_access_mail["reply_to"], "manager@example.test");
    assert_eq!(with_access_mail["reply_to_name"], original_name);
    let expected_with_access = with_access_mail["expected"].clone();

    // Creator transfers off the order company (still live in the tenant on OTHER_COMPANY).
    accounts
        .set_desk(db, &ctx.admin, COMPANY, MANAGER, false)
        .await?;
    let mut stale_fallback = fallback_ops.clone();
    stale_fallback[0].input["expected"] = expected_with_access;
    assert!(plans
        .commit(db, &admin_scope, &admin_browser, &stale_fallback)
        .await
        .is_err());
    let without_desk = plans.preview(db, &admin_browser, &fallback_ops).await?;
    assert_eq!(without_desk["valid"], true, "{without_desk}");
    assert!(without_desk["results"][0]["preview"]["result"]["reply_to"].is_null());
    assert!(without_desk["results"][0]["preview"]["result"]["reply_to_name"].is_null());

    // Regaining the desk restores the fallback; losing Purchasing order access clears it.
    accounts
        .set_desk(db, &ctx.admin, COMPANY, MANAGER, true)
        .await?;
    for denied in [MANAGE_ORDERS, VIEW] {
        grants
            .set_direct(db, &ctx.admin, MANAGER, denied, Some(Direct::Deny))
            .await?;
        let without_grant = plans.preview(db, &admin_browser, &fallback_ops).await?;
        assert_eq!(without_grant["valid"], true, "{without_grant}");
        assert!(without_grant["results"][0]["preview"]["result"]["reply_to"].is_null());
        grants
            .set_direct(db, &ctx.admin, MANAGER, denied, None)
            .await?;
    }

    // Losing company access after commit cancels the queued email before delivery.
    let before_dispatch = plans.preview(db, &admin_browser, &fallback_ops).await?;
    let before_dispatch_mail = &before_dispatch["results"][0]["preview"]["result"];
    assert_eq!(before_dispatch_mail["reply_to"], "manager@example.test");
    fallback_ops[0].input["expected"] = before_dispatch_mail["expected"].clone();
    plans
        .commit(db, &admin_scope, &admin_browser, &fallback_ops)
        .await?;
    accounts
        .set_desk(db, &ctx.admin, COMPANY, MANAGER, false)
        .await?;
    let fallback_get = json!({"company_id":COMPANY,"order_id":fallback_order.id});
    work(&ctx, db, async |db| {
        let found = registry.read(db, &admin_scope, key, &fallback_get).await?;
        Ok(found["result"]["record"]["email_status"] != "Being sent")
    })
    .await?;
    let cancelled = registry.read(db, &admin_scope, key, &fallback_get).await?;
    assert_eq!(
        cancelled["result"]["record"]["email_status"],
        "The email was not sent, so review it and send it again."
    );
    assert_eq!(mailbox_count()?, 1);
    let still_approved = purchasing
        .get_order(db, &admin_scope, COMPANY, fallback_order.id)
        .await?
        .unwrap();
    assert_eq!(still_approved.status, OrderStatus::Approved);

    accounts
        .set_desk(db, &ctx.admin, COMPANY, MANAGER, true)
        .await?;
    db.get()
        .await?
        .execute(
            "UPDATE user_identities SET email=$2 WHERE id=(SELECT identity_id FROM users WHERE id=$1)",
            &[&ADMIN, &"admin@example.test"],
        )
        .await?;
    accounts
        .logout(db, &admin_login.token, &admin_login.csrf)
        .await?;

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
