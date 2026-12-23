//! Writes for purchase returns. Pages and reviewed operations call these
//! functions, so a return follows one set of rules.

use super::{
    company_of, from_row, insert_event, insert_lines, line_from_row, line_json, list, list_in,
    load, to_json, validate_lines, GoodsReturn, NewGoodsReturn, Posted, ReturnQuery, ReturnStatus,
    COLUMNS, LINE_COLUMNS,
};
use crate::order_events::{self, before};
use crate::orders::{self, actor, locked, set_received, transition_in, Stamps};
use crate::validate::reason;
use crate::{
    authorize, finish, FieldError, OrderStatus, Outcome, Purchasing, Refusal, APPROVE_ORDERS,
    MANAGE_ORDERS, VIEW,
};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::json;

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &NewGoodsReturn,
) -> Result<Outcome<GoodsReturn>> {
    let tenant = scope.tenant();
    let Some(order_id) = input.order_id.filter(|id| *id > 0) else {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "order_id",
            crate::validate::BLANK,
        )])));
    };
    let why = match reason(&input.reason, true) {
        Ok(value) => value,
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let lines = match validate_lines(tx, scope, company_id, order_id, 0, &input.lines).await? {
        Ok(lines) => lines,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let actor = actor(scope);
    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_purchasing_returns(tenant_id,company_id,order_id,reason,created_by_user_id,created_by_impersonator_id,inserted_at,updated_at) \
                             VALUES($1,$2,$3,$4,$5,$6,now(),now()) RETURNING {COLUMNS}"
                        ),
                        &[&tenant, &company_id, &order_id, &why, &actor.0, &actor.1],
                    )
                    .await?;
                let goods = from_row(&row)?;
                let mut changes = vec![Change {
                    kind: "supply_chain.purchasing.return".into(),
                    id: goods.id,
                    old: json!({}),
                    new: to_json(&goods),
                }];
                insert_lines(sql, tenant, company_id, goods.id, &lines, &mut changes).await?;
                changes.push(
                    insert_event(sql, tenant, company_id, goods.id, None, "draft", actor, why.as_deref())
                        .await?,
                );
                Ok((goods.id, changes))
            })
        })
        .await?;
    reload(tx, tenant, company_id, id).await
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
    input: &NewGoodsReturn,
) -> Result<Outcome<GoodsReturn>> {
    let tenant = scope.tenant();
    let Some(current) = load(tx.sql(), tenant, company_id, return_id, true).await? else {
        return Ok(Outcome::Refused(Refusal::ReturnNotFound));
    };
    if current.status != ReturnStatus::Draft {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "draft",
        }));
    }
    let why = match reason(&input.reason, true) {
        Ok(value) => value,
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let lines = match validate_lines(
        tx,
        scope,
        company_id,
        current.order_id,
        current.id,
        &input.lines,
    )
    .await?
    {
        Ok(lines) => lines,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns SET reason=$3,updated_at=now() \
                         WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                    ),
                    &[&company_id, &current.id, &why],
                )
                .await?;
            let updated = from_row(&row)?;
            let mut changes = vec![Change {
                kind: "supply_chain.purchasing.return".into(),
                id: updated.id,
                old: to_json(&current),
                new: to_json(&updated),
            }];
            let gone = sql
                .query(
                    &format!("DELETE FROM supply_chain_purchasing_return_lines WHERE return_id=$1 RETURNING {LINE_COLUMNS}"),
                    &[&current.id],
                )
                .await?;
            for row in &gone {
                let line = line_from_row(row)?;
                changes.push(Change {
                    kind: "supply_chain.purchasing.return_line".into(),
                    id: line.id,
                    old: line_json(current.id, &line),
                    new: json!({}),
                });
            }
            insert_lines(sql, tenant, company_id, current.id, &lines, &mut changes).await?;
            Ok(((), changes))
        })
    })
    .await?;
    reload(tx, tenant, company_id, return_id).await
}

async fn reload(
    tx: &MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    id: i64,
) -> Result<Outcome<GoodsReturn>> {
    load(tx.sql(), tenant, company_id, id, false)
        .await?
        .map(Outcome::Saved)
        .ok_or(Error::Internal)
}

async fn transition(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
    from: ReturnStatus,
    to: ReturnStatus,
    sql_set: &'static str,
) -> Result<Outcome<GoodsReturn>> {
    let tenant = scope.tenant();
    let Some(current) = load(tx.sql(), tenant, company_id, return_id, true).await? else {
        return Ok(Outcome::Refused(Refusal::ReturnNotFound));
    };
    if current.status != from {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: to.as_str(),
        }));
    }
    let order = match locked(tx, scope, company_id, current.order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    if order.opening {
        return Ok(Outcome::Refused(Refusal::OpeningOrder));
    }
    let actor = actor(scope);
    let to_status = to.as_str();
    let from_status = from.as_str();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns SET status=$3{sql_set},updated_at=now() \
                         WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                    ),
                    &[&company_id, &current.id, &to_status, &actor.0],
                )
                .await?;
            let updated = from_row(&row)?;
            let mut changes = vec![Change {
                kind: "supply_chain.purchasing.return".into(),
                id: updated.id,
                old: to_json(&current),
                new: to_json(&updated),
            }];
            changes.push(
                insert_event(
                    sql,
                    tenant,
                    company_id,
                    current.id,
                    Some(from_status),
                    to_status,
                    actor,
                    current.reason.as_deref(),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;
    reload(tx, tenant, company_id, return_id).await
}

pub(crate) async fn submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
) -> Result<Outcome<GoodsReturn>> {
    transition(
        tx,
        scope,
        company_id,
        return_id,
        ReturnStatus::Draft,
        ReturnStatus::Submitted,
        ",submitted_by_user_id=$4,submitted_at=clock_timestamp()",
    )
    .await
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
) -> Result<Outcome<GoodsReturn>> {
    let tenant = scope.tenant();
    let Some(current) = load(tx.sql(), tenant, company_id, return_id, true).await? else {
        return Ok(Outcome::Refused(Refusal::ReturnNotFound));
    };
    if !matches!(
        current.status,
        ReturnStatus::Draft | ReturnStatus::Submitted
    ) {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "cancelled",
        }));
    }
    let actor = actor(scope);
    let from_status = current.status.as_str();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns SET status='cancelled',cancelled_at=clock_timestamp(),updated_at=now() \
                         WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                    ),
                    &[&company_id, &current.id],
                )
                .await?;
            let updated = from_row(&row)?;
            let mut changes = vec![Change {
                kind: "supply_chain.purchasing.return".into(),
                id: updated.id,
                old: to_json(&current),
                new: to_json(&updated),
            }];
            changes.push(
                insert_event(
                    sql, tenant, company_id, current.id, Some(from_status), "cancelled", actor,
                    current.reason.as_deref(),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;
    reload(tx, tenant, company_id, return_id).await
}

pub(crate) async fn post(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
) -> Result<Outcome<Posted>> {
    let tenant = scope.tenant();
    let Some(current) = load(tx.sql(), tenant, company_id, return_id, true).await? else {
        return Ok(Outcome::Refused(Refusal::ReturnNotFound));
    };
    if current.status != ReturnStatus::Submitted {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "posted",
        }));
    }
    let order = match locked(tx, scope, company_id, current.order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    if order.opening {
        return Ok(Outcome::Refused(Refusal::OpeningOrder));
    }
    if current.submitted_by_user_id == Some(scope.user()) {
        return Ok(Outcome::Refused(Refusal::OwnReturn));
    }
    let mut applied = Vec::new();
    for line in &current.lines {
        let Some(order_line) = order
            .lines
            .iter()
            .find(|item| item.id == line.order_line_id)
        else {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                "order_line_id",
                "is not a current line of this order",
            )])));
        };
        if line.quantity > order_line.received_quantity {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                "quantity",
                "is more than the received quantity still available to return",
            )])));
        }
        applied.push((
            order_line.clone(),
            order_line.received_quantity - line.quantity,
        ));
    }
    let actor = actor(scope);
    let reopen = order.status == OrderStatus::Closed;
    let order_id = order.id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            if reopen {
                transition_in(
                    sql, tenant, company_id, &order, OrderStatus::PartiallyReceived,
                    Stamps::Reopened, actor, current.reason.as_deref(), &mut changes,
                )
                .await?;
            }
            for (line, received) in &applied {
                set_received(sql, order_id, line, *received, &mut changes).await?;
            }
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns SET status='posted',posted_by_user_id=$3,posted_at=clock_timestamp(),updated_at=now() \
                         WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                    ),
                    &[&company_id, &current.id, &actor.0],
                )
                .await?;
            let updated = from_row(&row)?;
            changes.push(Change {
                kind: "supply_chain.purchasing.return".into(),
                id: updated.id,
                old: to_json(&current),
                new: to_json(&updated),
            });
            changes.push(
                insert_event(
                    sql, tenant, company_id, current.id, Some("submitted"), "posted", actor,
                    current.reason.as_deref(),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;
    let goods = match reload(tx, tenant, company_id, return_id).await? {
        Outcome::Saved(goods) => goods,
        other => {
            let _ = other;
            return Err(Error::Internal);
        }
    };
    let order = match orders::saved(tx, scope, company_id, order_id).await? {
        Outcome::Saved(order) => order,
        _ => return Err(Error::Internal),
    };
    Ok(Outcome::Saved(Posted { goods, order }))
}

macro_rules! save {
    ($self:ident, $db:ident, $scope:expr, $company:expr, $cap:expr, $action:literal, |$tx:ident| $body:expr) => {{
        let client = $db.get_mut().await?;
        let Some(mut $tx) = $self.begin(client, $scope, $company, $cap, $action).await? else {
            return Ok(Outcome::CompanyArchived);
        };
        let outcome = $body.await?;
        finish($tx, &outcome).await?;
        Ok(outcome)
    }};
}

impl Purchasing {
    pub async fn list_returns(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: ReturnQuery,
    ) -> Result<Vec<GoodsReturn>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        list(&**client, scope.tenant(), company_id, query).await
    }

    /// Purchase returns in each company of `companies`. An empty slice returns
    /// no rows. Company 0 is not found. Every id must be an operating company
    /// where the actor holds [`VIEW`]. A current company is not required.
    pub async fn list_returns_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: ReturnQuery,
    ) -> Result<Vec<GoodsReturn>> {
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        list_in(&**client, scope.tenant(), companies, query).await
    }

    pub async fn get_return(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        return_id: i64,
    ) -> Result<Option<GoodsReturn>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        load(&**client, scope.tenant(), company_id, return_id, false).await
    }

    /// One return in the tenant, authorized against the company that owns it.
    /// A missing return is `Ok(None)`. A desk is not required.
    pub async fn get_return_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        return_id: i64,
    ) -> Result<Option<GoodsReturn>> {
        if return_id < 1 {
            return Ok(None);
        }
        let client = db.get().await?;
        let Some(company) = company_of(&**client, scope.tenant(), return_id).await? else {
            return Ok(None);
        };
        authorize(&**client, scope, company, VIEW).await?;
        load(&**client, scope.tenant(), company, return_id, false).await
    }

    pub async fn create_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewGoodsReturn,
    ) -> Result<Outcome<GoodsReturn>> {
        save!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.return.save",
            |tx| { create(&mut tx, scope, company_id, input) }
        )
    }

    pub async fn update_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        return_id: i64,
        input: &NewGoodsReturn,
    ) -> Result<Outcome<GoodsReturn>> {
        save!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.return.save",
            |tx| { update(&mut tx, scope, company_id, return_id, input) }
        )
    }

    pub async fn submit_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        return_id: i64,
    ) -> Result<Outcome<GoodsReturn>> {
        save!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.return.submit",
            |tx| { submit(&mut tx, scope, company_id, return_id) }
        )
    }

    pub async fn cancel_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        return_id: i64,
    ) -> Result<Outcome<GoodsReturn>> {
        save!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.return.cancel",
            |tx| { cancel(&mut tx, scope, company_id, return_id) }
        )
    }

    /// Posts a submitted return. The submitter is refused. A closed order is
    /// reopened before its received quantities change, and the updated order
    /// snapshot is published in the same transaction.
    pub async fn post_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        return_id: i64,
    ) -> Result<Outcome<GoodsReturn>> {
        let client = db.get_mut().await?;
        let Some(mut tx) = self
            .begin(
                client,
                scope,
                company_id,
                APPROVE_ORDERS,
                "supply_chain.purchasing.return.post",
            )
            .await?
        else {
            return Ok(Outcome::CompanyArchived);
        };
        let order_id = match load(tx.sql(), scope.tenant(), company_id, return_id, false).await? {
            Some(existing) => existing.order_id,
            None => {
                let outcome = Outcome::Refused(Refusal::ReturnNotFound);
                finish(tx, &outcome).await?;
                return Ok(outcome);
            }
        };
        let earlier = before(&tx, company_id, order_id).await?;
        let outcome = post(&mut tx, scope, company_id, return_id).await?;
        let goods = match outcome {
            Outcome::Saved(posted) => {
                order_events::publish_return(
                    &self.events,
                    &mut tx,
                    company_id,
                    earlier,
                    posted.goods.id,
                    &Outcome::Saved(posted.order),
                )
                .await?;
                Outcome::Saved(posted.goods)
            }
            Outcome::Refused(refusal) => Outcome::Refused(refusal),
            Outcome::CompanyArchived => Outcome::CompanyArchived,
        };
        finish(tx, &goods).await?;
        Ok(goods)
    }
}
