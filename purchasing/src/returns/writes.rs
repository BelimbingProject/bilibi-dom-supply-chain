//! Writes for purchase returns. Pages, reviewed operations and Base Workflow
//! call these functions, so a return follows one set of rules.

use super::{
    company_of, from_row, insert_event, insert_lines, line_from_row, line_json, list, list_in,
    load, reserved, to_json, validate_lines, GoodsReturn, NewGoodsReturn, ReturnQuery,
    ReturnStatus, COLUMNS, LINE_COLUMNS,
};
use crate::order_events::{self, before};
use crate::orders::{self, actor, locked, set_received, transition_in, Stamps};
use crate::validate::{optional_text, reason};
use crate::{
    authorize, finish, FieldError, Order, OrderLine, OrderStatus, Outcome, Purchasing, Refusal,
    MANAGE_ORDERS, VIEW,
};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_events::Events;
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalOutcome;
use rust_decimal::Decimal;
use serde_json::json;
use tokio_postgres::GenericClient;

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
                    insert_event(
                        sql,
                        tenant,
                        company_id,
                        goods.id,
                        None,
                        "draft",
                        actor,
                        why.as_deref(),
                    )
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
    let actor = actor(scope);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns SET reason=$3,version=version+1,updated_at=now() \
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
            // An editor is a preparer even when someone else submits the draft.
            changes.push(
                insert_event(
                    sql, tenant, company_id, current.id, Some("draft"), "draft", actor, why.as_deref(),
                )
                .await?,
            );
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

pub(crate) async fn check_returnable_order(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    goods: &GoodsReturn,
    order: &Order,
) -> Result<std::result::Result<Vec<(OrderLine, Decimal)>, Refusal>> {
    if order.opening {
        return Ok(Err(Refusal::OpeningOrder));
    }
    if !matches!(
        order.status,
        OrderStatus::PartiallyReceived | OrderStatus::Closed
    ) {
        return Ok(Err(Refusal::InvalidTransition {
            status: order.status.as_str(),
            target: "returned",
        }));
    }
    if goods.lines.is_empty() {
        return Ok(Err(Refusal::NoLines));
    }
    let reservations = reserved(
        client,
        scope,
        goods.company_id,
        goods.order_id,
        goods.id,
        !goods.approval_pending,
    )
    .await?;
    let mut applied = Vec::with_capacity(goods.lines.len());
    for line in &goods.lines {
        let Some(order_line) = order
            .lines
            .iter()
            .find(|item| item.id == line.order_line_id)
        else {
            return Ok(Err(Refusal::Invalid(vec![FieldError::new(
                "order_line_id",
                "is not a current line of this order",
            )])));
        };
        let held = reservations
            .get(&order_line.id)
            .copied()
            .unwrap_or_default();
        if line.quantity + held > order_line.received_quantity {
            return Ok(Err(Refusal::Invalid(vec![FieldError::new(
                "quantity",
                format!(
                    "Check the receipts and other returns for order line {} ({} available, {} requested).",
                    order_line.line_number,
                    (order_line.received_quantity - held).max(Decimal::ZERO).normalize(),
                    line.quantity.normalize()
                ),
            )])));
        }
        applied.push((
            order_line.clone(),
            order_line.received_quantity - line.quantity,
        ));
    }
    Ok(Ok(applied))
}

/// Read-only preview check for `submit_return`: verifies the return can be
/// posted or routed and returns the return together with its priced order.
pub(crate) async fn check_submit(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    return_id: i64,
) -> Result<std::result::Result<(GoodsReturn, Order), Refusal>> {
    let Some(goods) = load(client, scope.tenant(), company_id, return_id, false).await? else {
        return Ok(Err(Refusal::ReturnNotFound));
    };
    if goods.status == ReturnStatus::Submitted && goods.approval_pending {
        return Ok(Err(Refusal::ManagedByWorkflow));
    }
    if !matches!(goods.status, ReturnStatus::Draft | ReturnStatus::Submitted) {
        return Ok(Err(Refusal::InvalidTransition {
            status: goods.status.as_str(),
            target: "posted",
        }));
    }
    let Some(order) = orders::get(client, scope, company_id, goods.order_id).await? else {
        return Ok(Err(Refusal::OrderNotFound));
    };
    if let Err(refusal) = check_returnable_order(client, scope, &goods, &order).await? {
        return Ok(Err(refusal));
    }
    Ok(Ok((goods, order)))
}

async fn post_locked(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    current: GoodsReturn,
    order: Order,
    applied: Vec<(OrderLine, Decimal)>,
    event_reason: Option<&str>,
) -> Result<GoodsReturn> {
    let earlier = before(tx, company_id, order.id).await?;
    let tenant = scope.tenant();
    let actor = actor(scope);
    let reopen = order.status == OrderStatus::Closed;
    let order_id = order.id;
    let return_id = current.id;
    let from_status = current.status.as_str();
    let note = event_reason
        .map(str::to_owned)
        .or_else(|| current.reason.clone());
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            if reopen {
                transition_in(
                    sql,
                    tenant,
                    company_id,
                    &order,
                    OrderStatus::PartiallyReceived,
                    Stamps::Reopened,
                    actor,
                    current.reason.as_deref(),
                    &mut changes,
                )
                .await?;
            }
            for (line, received) in &applied {
                set_received(sql, order_id, line, *received, &mut changes).await?;
            }
            let link_clause = if current.approval_pending {
                ""
            } else {
                ",approval_request_id=NULL"
            };
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_returns \
                         SET status='posted', \
                             submitted_by_user_id=COALESCE(submitted_by_user_id,$3), \
                             submitted_at=COALESCE(submitted_at,clock_timestamp()), \
                             posted_by_user_id=$3, \
                             posted_at=clock_timestamp(), \
                             approval_pending=false{link_clause}, \
                             version=version+1, \
                             updated_at=now() \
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
                    sql,
                    tenant,
                    company_id,
                    current.id,
                    Some(from_status),
                    "posted",
                    actor,
                    note.as_deref(),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;
    let goods = match reload(tx, tenant, company_id, return_id).await? {
        Outcome::Saved(goods) => goods,
        _ => return Err(Error::Internal),
    };
    let order = match orders::saved(tx, scope, company_id, order_id).await? {
        Outcome::Saved(order) => order,
        _ => return Err(Error::Internal),
    };
    order_events::publish_return(
        events,
        tx,
        company_id,
        earlier,
        goods.id,
        &Outcome::Saved(order),
    )
    .await?;
    Ok(goods)
}

pub(crate) async fn submit(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
    expected: Option<&str>,
) -> Result<Outcome<GoodsReturn>> {
    let tenant = scope.tenant();
    let Some(current) = load(tx.sql(), tenant, company_id, return_id, true).await? else {
        return Ok(Outcome::Refused(Refusal::ReturnNotFound));
    };
    if current.status == ReturnStatus::Submitted && current.approval_pending {
        return Ok(Outcome::Refused(Refusal::ManagedByWorkflow));
    }
    if !matches!(
        current.status,
        ReturnStatus::Draft | ReturnStatus::Submitted
    ) {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "posted",
        }));
    }
    let order = match locked(tx, scope, company_id, current.order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let applied = match check_returnable_order(tx.sql(), scope, &current, &order).await? {
        Ok(applied) => applied,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let policy_id = crate::return_approval::policy_on(tx.sql(), scope, company_id).await?;
    if let Some(given) = expected {
        if given != crate::return_approval::submit_expected(&current, &order, policy_id) {
            return Ok(Outcome::Refused(Refusal::RuleChanged));
        }
    }
    if policy_id == 0 {
        return post_locked(events, tx, scope, company_id, current, order, applied, None)
            .await
            .map(Outcome::Saved);
    }

    let prior = current.approval_request_id;
    let submitted = if current.status == ReturnStatus::Draft {
        let actor = actor(scope);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_purchasing_returns \
                             SET status='submitted',submitted_by_user_id=$3,submitted_at=clock_timestamp(),version=version+1,updated_at=now() \
                             WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                        ),
                        &[&company_id, &current.id, &actor.0],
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
                        Some("draft"),
                        "submitted",
                        actor,
                        current.reason.as_deref(),
                    )
                    .await?,
                );
                Ok(((), changes))
            })
        })
        .await?;
        match reload(tx, tenant, company_id, return_id).await? {
            Outcome::Saved(goods) => goods,
            _ => return Err(Error::Internal),
        }
    } else {
        current
    };
    let request_id =
        crate::return_approval::submit_round(tx, scope, submitted.id, submitted.version, prior)
            .await?;
    crate::return_approval::link_workflow(tx, company_id, &submitted, request_id).await?;
    reload(tx, tenant, company_id, return_id).await
}

pub(crate) async fn apply_workflow_outcome(
    events: &Events,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    return_id: i64,
    outcome: ApprovalOutcome,
    reason_text: &str,
) -> Result<()> {
    let tenant = scope.tenant();
    let current = load(tx.sql(), tenant, company_id, return_id, true)
        .await?
        .ok_or(Error::NotFound)?;
    if current.status != ReturnStatus::Submitted || !current.approval_pending {
        return Err(Error::Conflict);
    }
    let note = optional_text("reason", reason_text, 500).map_err(|_| Error::Invalid)?;
    let (target, stamps) = match outcome {
        ApprovalOutcome::Approved => {
            let order = locked(tx, scope, company_id, current.order_id)
                .await?
                .map_err(|_| Error::Conflict)?;
            let applied = check_returnable_order(tx.sql(), scope, &current, &order)
                .await?
                .map_err(|why| Error::refused(why.text()))?;
            post_locked(
                events,
                tx,
                scope,
                company_id,
                current,
                order,
                applied,
                note.as_deref(),
            )
            .await?;
            return Ok(());
        }
        ApprovalOutcome::Rejected => ("cancelled", "cancelled_at=clock_timestamp()"),
        ApprovalOutcome::Recalled => ("draft", "submitted_by_user_id=NULL,submitted_at=NULL"),
    };
    let actor = actor(scope);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql.query_one(
                &format!(
                    "UPDATE supply_chain_purchasing_returns \
                     SET status=$3,{stamps},approval_pending=false,version=version+1,updated_at=now() \
                     WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                ),
                &[&company_id, &current.id, &target],
            ).await?;
            let updated = from_row(&row)?;
            let changes = vec![
                Change {
                    kind: "supply_chain.purchasing.return".into(),
                    id: updated.id,
                    old: to_json(&current),
                    new: to_json(&updated),
                },
                insert_event(sql, tenant, company_id, current.id, Some("submitted"), target, actor, note.as_deref()).await?,
            ];
            Ok(((), changes))
        })
    }).await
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
    if current.status == ReturnStatus::Submitted && current.approval_pending {
        return Ok(Outcome::Refused(Refusal::ManagedByWorkflow));
    }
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
                        "UPDATE supply_chain_purchasing_returns SET status='cancelled',cancelled_at=clock_timestamp(),version=version+1,updated_at=now() \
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
                    sql,
                    tenant,
                    company_id,
                    current.id,
                    Some(from_status),
                    "cancelled",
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
    /// A missing return is `Ok(None)`. A current company is not required.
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

    /// Posts a draft (or unlinked submitted) purchase return directly when the
    /// company has no published purchase-return approval rule (also requiring
    /// [`crate::CONFIRM_DIRECT`]), reducing received quantities, reopening a
    /// closed order and publishing the updated order snapshot in one
    /// transaction. When a rule is published, routes the return into a
    /// `base/workflow` approval round instead.
    pub async fn submit_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        return_id: i64,
    ) -> Result<Outcome<GoodsReturn>> {
        let events = self.events.clone();
        save!(
            self,
            db,
            scope,
            company_id,
            MANAGE_ORDERS,
            "supply_chain.purchasing.return.submit",
            |tx| { submit(&events, &mut tx, scope, company_id, return_id, None) }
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
}
