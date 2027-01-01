//! Approval notifications go to approvers of the record's company.
use bilibi_database::Result;
use bilibi_supply_chain_purchasing::{APPROVE_ORDERS, CONFIRM_DIRECT, MANAGE_ORDERS, VIEW};

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const ORDER_GRANTS: &[&str] = &[VIEW, MANAGE_ORDERS, APPROVE_ORDERS, CONFIRM_DIRECT];

/// Approvers who work in the buying company by desk or All desks, and an
/// approver who works only in another company.
pub(crate) struct OrderApprovers {
    here: i64,
    all_desks: i64,
    elsewhere: i64,
}

impl OrderApprovers {
    pub(crate) async fn add(client: &tokio_postgres::Client) -> Result<Self> {
        let other: i64 = client
            .query_one(
                "SELECT min(company_id) FROM user_desks WHERE tenant_id=$1 AND company_id<>$2",
                &[&TENANT, &COMPANY],
            )
            .await?
            .try_get(0)?;
        Ok(Self {
            here: desk_approver(client, "approver-here@example.test", COMPANY).await?,
            all_desks: all_desks_approver(client).await?,
            elsewhere: desk_approver(client, "approver-elsewhere@example.test", other).await?,
        })
    }

    /// Whether only the buying company's approvers have a notification whose
    /// title contains `title`.
    pub(crate) async fn only_here(
        &self,
        client: &tokio_postgres::Client,
        title: &str,
    ) -> Result<bool> {
        let mut told = Vec::new();
        for user in [self.here, self.all_desks, self.elsewhere] {
            let any: bool = client
                .query_one(
                    "SELECT EXISTS(SELECT 1 FROM notifications
                     WHERE tenant_id=$1 AND user_id=$2 AND strpos(title,$3)>0)",
                    &[&TENANT, &user, &title],
                )
                .await?
                .get(0);
            told.push(any);
        }
        Ok(told == [true, true, false])
    }
}

async fn account(client: &tokio_postgres::Client, email: &str, all_desks: bool) -> Result<i64> {
    Ok(client
        .query_one(
            "WITH identity AS (
               INSERT INTO user_identities(kind,email,password_hash,last_tenant_id)
               VALUES('staff',$2,'not-a-sign-in',$1) RETURNING id
             )
             INSERT INTO users(tenant_id,identity_id,kind,name,all_desks)
             SELECT $1,id,'staff',$2,$3 FROM identity RETURNING id",
            &[&TENANT, &email, &all_desks],
        )
        .await?
        .get(0))
}

async fn desk_approver(client: &tokio_postgres::Client, email: &str, company: i64) -> Result<i64> {
    let user = account(client, email, false).await?;
    client
        .execute(
            "INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES($1,$2,$3)",
            &[&TENANT, &user, &company],
        )
        .await?;
    client
        .execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed)
             SELECT $1,$2,key,true FROM unnest($3::text[]) key",
            &[&TENANT, &user, &ORDER_GRANTS],
        )
        .await?;
    Ok(user)
}

async fn all_desks_approver(client: &tokio_postgres::Client) -> Result<i64> {
    let user = account(client, "approver-all-desks@example.test", true).await?;
    client
        .execute(
            "INSERT INTO roles(tenant_id,company_id,name)
             SELECT $1,$2,'Purchasing role ' || n FROM generate_series(1,500) n",
            &[&TENANT, &COMPANY],
        )
        .await?;
    client
        .execute(
            "WITH role AS (
               INSERT INTO roles(tenant_id,company_id,name)
               VALUES($1,$2,'Regional order approver') RETURNING id
             ), grants AS (
               INSERT INTO role_capabilities(tenant_id,role_id,capability)
               SELECT $1,id,key FROM role CROSS JOIN unnest($4::text[]) key
             )
             INSERT INTO principal_roles(tenant_id,user_id,role_id,company_id)
             SELECT $1,$3,id,$2 FROM role",
            &[&TENANT, &COMPANY, &user, &ORDER_GRANTS],
        )
        .await?;
    Ok(user)
}
