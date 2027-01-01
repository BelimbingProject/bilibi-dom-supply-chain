//! Approval notifications go to approvers of the record's company.
use bilibi_database::Result;
use bilibi_supply_chain_purchasing::{APPROVE_ORDERS, CONFIRM_DIRECT, MANAGE_ORDERS, VIEW};

const TENANT: i64 = 1;
const COMPANY: i64 = 1;

/// Two staff accounts with the same order grants: one has its desk in the
/// buying company, the other only in another company of the tenant.
pub(crate) struct OrderApprovers {
    here: i64,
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
            here: account(client, "approver-here@example.test", COMPANY).await?,
            elsewhere: account(client, "approver-elsewhere@example.test", other).await?,
        })
    }

    /// Whether only the buying company's approver has a notification whose
    /// title contains `title`.
    pub(crate) async fn only_here(
        &self,
        client: &tokio_postgres::Client,
        title: &str,
    ) -> Result<bool> {
        let mut told = Vec::new();
        for user in [self.here, self.elsewhere] {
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
        Ok(told == [true, false])
    }
}

async fn account(client: &tokio_postgres::Client, email: &str, company: i64) -> Result<i64> {
    let user: i64 = client
        .query_one(
            "WITH identity AS (
               INSERT INTO user_identities(kind,email,password_hash,last_tenant_id)
               VALUES('staff',$2,'not-a-sign-in',$1) RETURNING id
             )
             INSERT INTO users(tenant_id,identity_id,kind,name)
             SELECT $1,id,'staff',$2 FROM identity RETURNING id",
            &[&TENANT, &email],
        )
        .await?
        .get(0);
    client
        .execute(
            "INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES($1,$2,$3)",
            &[&TENANT, &user, &company],
        )
        .await?;
    let keys = vec![VIEW, MANAGE_ORDERS, APPROVE_ORDERS, CONFIRM_DIRECT];
    client
        .execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed)
             SELECT $1,$2,key,true FROM unnest($3::text[]) key",
            &[&TENANT, &user, &keys],
        )
        .await?;
    Ok(user)
}
