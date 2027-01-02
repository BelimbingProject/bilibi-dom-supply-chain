//! Approver lookup checks every candidate account against the same rules:
//! live staff standing, company capability and direct denials, and reach in
//! the buying company.
use crate::{bootstrap, COMPANY, OTHER_COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, NewSupplier, Outcome, Purchasing, CONFIRM_DIRECT, MANAGE_ORDERS,
    SERVICE, VIEW,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use bilibi_user::UserService;
use serde_json::json;
use std::collections::HashMap;

const BUYER: i64 = 7;
const GRANTS: &[&str] = &[VIEW, MANAGE_ORDERS, CONFIRM_DIRECT];

fn check(holds: bool, label: &str) -> Result<()> {
    if holds {
        Ok(())
    } else {
        eprintln!("approver reads proof: {label}");
        Err(Error::Internal)
    }
}

fn saved<T>(outcome: Outcome<T>, what: &str) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        Outcome::Refused(refusal) => {
            eprintln!("approver reads proof: {what} refused: {}", refusal.text());
            Err(Error::Internal)
        }
        Outcome::CompanyArchived => {
            eprintln!("approver reads proof: {what}: company archived");
            Err(Error::Internal)
        }
    }
}

async fn marker(db: &mut Db, label: &str) -> Result<()> {
    let client = db.get().await?;
    client
        .simple_query(&format!("SELECT 'FM_COUNT_{label}'"))
        .await?;
    Ok(())
}

async fn account(
    client: &tokio_postgres::Client,
    id: i64,
    email: &str,
    all_desks: bool,
    status: &str,
) -> Result<()> {
    client
        .execute(
            "INSERT INTO user_identities(id,kind,email,password_hash,last_tenant_id) OVERRIDING SYSTEM VALUE \
             VALUES($1,'staff',$2,'not-a-sign-in',$3)",
            &[&id, &email, &TENANT],
        )
        .await?;
    client
        .execute(
            "INSERT INTO users(id,tenant_id,identity_id,kind,name,all_desks,status) OVERRIDING SYSTEM VALUE \
             VALUES($1,$2,$1,'staff',$3,$4,$5)",
            &[&id, &TENANT, &email, &all_desks, &status],
        )
        .await?;
    Ok(())
}

async fn grant(
    client: &tokio_postgres::Client,
    id: i64,
    allowed: &[&str],
    denied: &[&str],
) -> Result<()> {
    client
        .execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed) \
             SELECT $1,$2,key,true FROM unnest($3::text[]) key",
            &[&TENANT, &id, &allowed],
        )
        .await?;
    client
        .execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed) \
             SELECT $1,$2,key,false FROM unnest($3::text[]) key",
            &[&TENANT, &id, &denied],
        )
        .await?;
    Ok(())
}

async fn desk(client: &tokio_postgres::Client, id: i64, company: i64) -> Result<()> {
    client
        .execute(
            "INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES($1,$2,$3)",
            &[&TENANT, &id, &company],
        )
        .await?;
    Ok(())
}

async fn role_approver(client: &tokio_postgres::Client, id: i64) -> Result<()> {
    account(client, id, "approver-role@example.test", true, "active").await?;
    client
        .execute(
            "INSERT INTO roles(tenant_id,company_id,name) \
             SELECT $1,$2,'Approver reads role ' || n FROM generate_series(1,120) n",
            &[&TENANT, &COMPANY],
        )
        .await?;
    client
        .execute(
            "WITH role AS (
               INSERT INTO roles(tenant_id,company_id,name) VALUES($1,$2,'Regional approver') RETURNING id
             ), grants AS (
               INSERT INTO role_capabilities(tenant_id,role_id,capability)
               SELECT $1,id,key FROM role CROSS JOIN unnest($4::text[]) key
             )
             INSERT INTO principal_roles(tenant_id,user_id,role_id,company_id)
             SELECT $1,$3,id,$2 FROM role",
            &[&TENANT, &COMPANY, &id, &GRANTS],
        )
        .await?;
    Ok(())
}

pub async fn run_approver_reads(url: &str) -> Result<()> {
    let ctx = bootstrap(url).await?;
    let mut unit = ctx.pool.open();
    let db = &mut unit;
    let client = bilibi_walkthrough_fixture::checking().await?;
    let users = ctx.services.get::<UserService>("core/user.accounts")?;
    let sessions = ctx
        .services
        .get::<bilibi_session::Sessions>("base/session.sessions")?;
    let login = users
        .login(
            db,
            "contractor@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let buyer = sessions.check(&**db.get().await?, &login.token).await?;
    desk(&client, BUYER, COMPANY).await?;
    grant(&client, BUYER, &[VIEW, MANAGE_ORDERS], &[]).await?;

    // Eligible: explicit desk, direct grants.
    for id in [1000, 1001] {
        account(
            &client,
            id,
            &format!("approver-{id}@example.test"),
            false,
            "active",
        )
        .await?;
        desk(&client, id, COMPANY).await?;
        grant(&client, id, GRANTS, &[]).await?;
    }
    // Eligible: All desks, direct grants.
    account(
        &client,
        1002,
        "approver-all-desks@example.test",
        true,
        "active",
    )
    .await?;
    grant(&client, 1002, GRANTS, &[]).await?;
    // Eligible: All desks, company-bound role beyond the first role page.
    role_approver(&client, 1003).await?;
    // Refused: explicit denial of the asked capability.
    account(
        &client,
        1004,
        "approver-denied@example.test",
        false,
        "active",
    )
    .await?;
    desk(&client, 1004, COMPANY).await?;
    grant(&client, 1004, &[VIEW, MANAGE_ORDERS], &[CONFIRM_DIRECT]).await?;
    // Refused: not active.
    account(
        &client,
        1005,
        "approver-inactive@example.test",
        false,
        "suspended",
    )
    .await?;
    desk(&client, 1005, COMPANY).await?;
    grant(&client, 1005, GRANTS, &[]).await?;
    // Refused: works only in another company.
    account(
        &client,
        1006,
        "approver-other-company@example.test",
        false,
        "active",
    )
    .await?;
    desk(&client, 1006, OTHER_COMPANY).await?;
    grant(&client, 1006, GRANTS, &[]).await?;
    // Refused: no view capability.
    account(
        &client,
        1007,
        "approver-no-view@example.test",
        false,
        "active",
    )
    .await?;
    desk(&client, 1007, COMPANY).await?;
    grant(&client, 1007, &[MANAGE_ORDERS, CONFIRM_DIRECT], &[]).await?;
    // Refused: no manage orders capability.
    account(
        &client,
        1008,
        "approver-no-manage@example.test",
        false,
        "active",
    )
    .await?;
    desk(&client, 1008, COMPANY).await?;
    grant(&client, 1008, &[VIEW, CONFIRM_DIRECT], &[]).await?;
    // Refused: deleted account.
    account(
        &client,
        1009,
        "approver-deleted@example.test",
        false,
        "active",
    )
    .await?;
    desk(&client, 1009, COMPANY).await?;
    grant(&client, 1009, GRANTS, &[]).await?;
    client
        .execute(
            "UPDATE users SET deleted_at=now() WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &1009_i64],
        )
        .await?;
    // Refused: denied view while working through All desks.
    account(
        &client,
        1010,
        "approver-denied-view@example.test",
        true,
        "active",
    )
    .await?;
    grant(&client, 1010, &[MANAGE_ORDERS, CONFIRM_DIRECT], &[VIEW]).await?;
    // Refused: active user row, but its sign-in identity is deleted. A notice
    // would still be delivered to this user row if the approver lookup returned it.
    account(
        &client,
        1011,
        "approver-deleted-identity@example.test",
        false,
        "active",
    )
    .await?;
    desk(&client, 1011, COMPANY).await?;
    grant(&client, 1011, GRANTS, &[]).await?;
    client
        .execute(
            "UPDATE user_identities SET status='deleted', deleted_at=now() WHERE id=$1",
            &[&1011_i64],
        )
        .await?;
    // Eligible batch past the recipient limit.
    for id in 1100..1600 {
        account(
            &client,
            id,
            &format!("approver-{id}@example.test"),
            false,
            "active",
        )
        .await?;
        desk(&client, id, COMPANY).await?;
        grant(&client, id, GRANTS, &[]).await?;
    }

    let p = ctx.services.get::<Purchasing>(SERVICE)?;
    let supplier = saved(
        p.create_supplier(
            db,
            &ctx.manager,
            COMPANY,
            &NewSupplier {
                code: "AR-SUP".into(),
                name: "Approver Reads Supplier".into(),
                ..NewSupplier::default()
            },
        )
        .await?,
        "supplier",
    )?;
    let order = saved(
        p.create_order(
            db,
            &buyer,
            COMPANY,
            &NewOrder {
                supplier_id: Some(supplier.id),
                currency_code: "MYR".into(),
                reference: "APPROVER-READS".into(),
                lines: vec![NewOrderLine {
                    description: "Approver reads item".into(),
                    quantity: "1".into(),
                    unit: "pcs".into(),
                    unit_price: "10.00".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?,
        "order",
    )?;
    let pages = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "order",
            scope: Some(&buyer),
            path: &HashMap::from([("id".into(), order.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    page.update(LiveRequest {
        db,
        scope: &buyer,
        credential: &login.token,
        input: LiveInput::Refresh,
    })
    .await?;
    let submit = json!({"type":"transition","action":"submit"});
    println!("STEP 01 order confirmation lookup");
    marker(db, "START_01").await?;
    let view = page
        .update(LiveRequest {
            db,
            scope: &buyer,
            credential: &login.token,
            input: LiveInput::Event(&submit),
        })
        .await?;
    marker(db, "END_01").await?;
    check(
        view.html.contains("Waiting for confirmation"),
        "order waits for confirmation",
    )?;
    let after = p
        .get_order(db, &buyer, COMPANY, order.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        after.confirmation_requested,
        "confirmation_requested is set",
    )?;
    let title = format!("Purchase order {} needs confirmation", order.order_number);
    let notified = recipients(&client, &title).await?;
    println!("RECIPIENTS {} {:?}", notified.len(), notified);
    check(notified.contains(&1000), "explicit desk approver is told")?;
    check(
        notified.contains(&1001),
        "second explicit desk approver is told",
    )?;
    check(notified.contains(&1002), "All desks approver is told")?;
    check(notified.contains(&1003), "role approver is told")?;
    for refused in [1004, 1005, 1006, 1007, 1008, 1009, 1010, 1011] {
        check(
            !notified.contains(&refused),
            &format!("refused account {refused} is not told"),
        )?;
    }
    check(notified.len() == 500, "exactly the recipient limit is told")?;
    check(
        !notified.contains(&1599),
        "the account past the limit is not told",
    )?;
    let mut expected = vec![1, 4, 1000, 1001, 1002, 1003];
    expected.extend(1100..=1593);
    check(
        notified == expected,
        "the first 500 eligible accounts in id order are told",
    )?;

    // A new lookup sees changed desks and grants: nothing is kept from the last one.
    client
        .execute(
            "DELETE FROM user_desks WHERE tenant_id=$1 AND user_id=1000 AND company_id=$2",
            &[&TENANT, &COMPANY],
        )
        .await?;
    client
        .execute(
            "UPDATE principal_capabilities SET is_allowed=true \
             WHERE tenant_id=$1 AND user_id=1004 AND capability=$2 AND NOT is_allowed",
            &[&TENANT, &CONFIRM_DIRECT],
        )
        .await?;
    let second = saved(
        p.create_order(
            db,
            &buyer,
            COMPANY,
            &NewOrder {
                supplier_id: Some(supplier.id),
                currency_code: "MYR".into(),
                reference: "APPROVER-READS-2".into(),
                lines: vec![NewOrderLine {
                    description: "Approver reads second item".into(),
                    quantity: "1".into(),
                    unit: "pcs".into(),
                    unit_price: "10.00".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?,
        "second order",
    )?;
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "order",
            scope: Some(&buyer),
            path: &HashMap::from([("id".into(), second.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    page.update(LiveRequest {
        db,
        scope: &buyer,
        credential: &login.token,
        input: LiveInput::Refresh,
    })
    .await?;
    println!("STEP 02 order confirmation lookup after access changes");
    marker(db, "START_02").await?;
    page.update(LiveRequest {
        db,
        scope: &buyer,
        credential: &login.token,
        input: LiveInput::Event(&submit),
    })
    .await?;
    marker(db, "END_02").await?;
    let second_title = format!("Purchase order {} needs confirmation", second.order_number);
    let notified = recipients(&client, &second_title).await?;
    check(!notified.contains(&1000), "a removed desk is not reused")?;
    check(notified.contains(&1004), "a lifted denial is seen at once")?;
    let mut expected = vec![1, 4, 1001, 1002, 1003, 1004];
    expected.extend(1100..=1593);
    check(
        notified == expected,
        "the next lookup finds its own recipients",
    )?;
    println!("Approver reads proof passed.");
    Ok(())
}

async fn recipients(client: &tokio_postgres::Client, title: &str) -> Result<Vec<i64>> {
    Ok(client
        .query(
            "SELECT user_id FROM notifications WHERE tenant_id=$1 AND title=$2 ORDER BY user_id",
            &[&TENANT, &title],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}
