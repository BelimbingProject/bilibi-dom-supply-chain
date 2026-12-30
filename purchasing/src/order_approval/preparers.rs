use crate::{Order, OrderStatus};
use bilibi_database::Result;
use bilibi_principal_directory::{PrincipalDirectory, PrincipalKind, PrincipalRef, Query};
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalIdentities;
use std::collections::HashMap;
use tokio_postgres::Transaction;

#[derive(Clone, Copy)]
pub(super) struct Actor {
    user_id: i64,
    impersonator_id: Option<i64>,
}

pub(super) struct RoundPreparers {
    pub(super) accounts: ApprovalIdentities,
    pub(super) shown: Actor,
}

fn insert_actor(accounts: &mut ApprovalIdentities, actor: Actor) {
    accounts.accounts.insert(actor.user_id);
    if let Some(impersonator) = actor.impersonator_id.filter(|&id| id > 0) {
        accounts.accounts.insert(impersonator);
    }
}

async fn latest_amendment(sql: &Transaction<'_>, order: &Order) -> Result<Option<Actor>> {
    if order.amendment_count == 0 {
        return Ok(None);
    }
    if let Some(amendment) = order
        .amendments
        .iter()
        .rfind(|a| a.amendment_number == order.amendment_count)
    {
        return Ok(Some(Actor {
            user_id: amendment.amended_by_user_id,
            impersonator_id: amendment.amended_by_impersonator_id,
        }));
    }
    match sql
        .query_opt(
            "SELECT amended_by_user_id,amended_by_impersonator_id \
             FROM supply_chain_purchasing_order_amendments \
             WHERE order_id=$1 AND amendment_number=$2",
            &[&order.id, &order.amendment_count],
        )
        .await?
    {
        Some(row) => Ok(Some(Actor {
            user_id: row.try_get(0)?,
            impersonator_id: row.try_get(1)?,
        })),
        None => Ok(None),
    }
}

async fn latest_submission(
    sql: &Transaction<'_>,
    order: &Order,
    amendment: Option<Actor>,
) -> Result<Option<Actor>> {
    let Some(user_id) = order.submitted_by_user_id else {
        return Ok(order
            .events
            .iter()
            .rfind(|event| event.to_status == OrderStatus::Submitted)
            .map(|event| Actor {
                user_id: event.actor_user_id,
                impersonator_id: event.actor_impersonator_id,
            }));
    };
    let impersonator_id = if !order.events.is_empty() {
        let matched = order.submitted_at.and_then(|submitted_at| {
            order.events.iter().find(|event| {
                event.to_status == OrderStatus::Submitted
                    && event.actor_user_id == user_id
                    && event.occurred_at >= submitted_at
            })
        });
        if let Some(event) = matched {
            event.actor_impersonator_id
        } else if let Some(amend) = amendment.filter(|a| a.user_id == user_id) {
            amend.impersonator_id
        } else {
            order
                .events
                .iter()
                .rfind(|event| {
                    event.to_status == OrderStatus::Submitted
                        && event.actor_user_id == user_id
                        && (event.reason.is_none()
                            || event.from_status != Some(OrderStatus::Submitted))
                })
                .and_then(|event| event.actor_impersonator_id)
        }
    } else {
        let matched = sql
            .query_opt(
                "SELECT e.actor_impersonator_id \
                 FROM supply_chain_purchasing_order_events e \
                 JOIN supply_chain_purchasing_orders o ON o.id = e.order_id \
                 WHERE e.order_id=$1 AND e.to_status='submitted' AND e.actor_user_id=$2 \
                   AND o.submitted_at IS NOT NULL AND e.occurred_at >= o.submitted_at \
                 ORDER BY e.id ASC LIMIT 1",
                &[&order.id, &user_id],
            )
            .await?;
        if let Some(row) = matched {
            row.try_get(0)?
        } else if let Some(amend) = amendment.filter(|a| a.user_id == user_id) {
            amend.impersonator_id
        } else {
            match sql
                .query_opt(
                    "SELECT actor_impersonator_id \
                     FROM supply_chain_purchasing_order_events \
                     WHERE order_id=$1 AND to_status='submitted' AND actor_user_id=$2 \
                       AND (reason IS NULL OR from_status IS DISTINCT FROM 'submitted') \
                     ORDER BY id DESC LIMIT 1",
                    &[&order.id, &user_id],
                )
                .await?
            {
                Some(row) => row.try_get(0)?,
                None => None,
            }
        }
    };
    Ok(Some(Actor {
        user_id,
        impersonator_id,
    }))
}

pub(super) async fn round_preparers(
    sql: &Transaction<'_>,
    order: &Order,
) -> Result<RoundPreparers> {
    let creator = Actor {
        user_id: order.created_by_user_id,
        impersonator_id: order.created_by_impersonator_id,
    };
    let amendment = latest_amendment(sql, order).await?;
    let submission = latest_submission(sql, order, amendment).await?;
    let active_submission = submission.filter(|_| order.submitted_by_user_id.is_some());
    let mut accounts = ApprovalIdentities::default();
    if order.amendment_count == 0 {
        insert_actor(&mut accounts, creator);
        if let Some(sub) = active_submission {
            insert_actor(&mut accounts, sub);
        }
    } else {
        if let Some(sub) = active_submission {
            insert_actor(&mut accounts, sub);
        }
        if let Some(amend) = amendment {
            insert_actor(&mut accounts, amend);
        }
    }
    Ok(RoundPreparers {
        accounts,
        shown: submission.or(amendment).unwrap_or(creator),
    })
}

pub(super) async fn resolve_actor(
    directory: &PrincipalDirectory,
    sql: &Transaction<'_>,
    scope: &Scope,
    actor: Actor,
) -> Option<String> {
    let user = PrincipalRef::new(PrincipalKind::User, actor.user_id).ok()?;
    let impersonator = actor.impersonator_id.filter(|&id| id > 0).and_then(|id| {
        PrincipalRef::new(PrincipalKind::User, id)
            .ok()
            .map(|principal| (id, principal))
    });
    let mut refs = vec![user];
    if let Some((_, imp)) = impersonator.filter(|&(id, _)| id != actor.user_id) {
        refs.push(imp);
    }
    let ranked = directory
        .rank(sql, scope, &refs, &Query::default())
        .await
        .ok();
    let label = |principal: PrincipalRef| {
        ranked
            .as_ref()
            .map_or_else(|| principal.durable_label(), |names| names.label(principal))
    };
    let mut names = HashMap::new();
    names.insert(actor.user_id, label(user));
    if let Some((imp_id, imp)) = impersonator {
        names.insert(imp_id, label(imp));
    }
    Some(crate::web::actor_label(
        &names,
        actor.user_id,
        actor.impersonator_id,
    ))
}
