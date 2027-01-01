//! Goods received against a delivery notice. Receiving names the notice a
//! receipt answers and calls these on its own mutation transaction when it
//! posts or reverses, so the receipt, the order and the notice commit
//! together. Every receipt posted or reversed against an order, whether or
//! not it names a notice, settles that order's submitted, accepted and
//! received notices: one is `received` when goods arrived on it and nothing
//! is still to come. Only a reversal opens a received notice again.
use crate::delivery::{get_notice, lock_notice, transition_refusal};
use crate::delivery_types::{
    DeliveryNotice, DeliveryStatus, NoticeForReceipt, NoticeLineForReceipt,
};
use crate::{authorize, order_changes, orders, Outcome, Purchasing, ReceiptLine, Refusal};
use crate::{RECEIVE_ORDERS, VIEW};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::HashMap;
use tokio_postgres::GenericClient;

/// Proves the reader may open the notice: purchasing view, or the receiving
/// seam alone. Answers whether the reader holds the full view.
async fn reader(client: &(impl GenericClient + Sync), scope: &Scope, company: i64) -> Result<bool> {
    let full = bilibi_authz::companies_reaching(client, scope, &[company], &[VIEW])
        .await?
        .contains(&company);
    authorize(
        client,
        scope,
        company,
        if full { VIEW } else { RECEIVE_ORDERS },
    )
    .await?;
    Ok(full)
}

async fn company_of(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    notice_id: i64,
) -> Result<Option<i64>> {
    Ok(client
        .query_opt(
            "SELECT company_id FROM supply_chain_purchasing_delivery_notices \
             WHERE tenant_id=$1 AND id=$2 AND company_id>0",
            &[&tenant, &notice_id],
        )
        .await?
        .map(|row| row.get(0)))
}

impl Purchasing {
    /// One delivery notice by its id alone, for its own page: authorized in
    /// the company that owns it, by [`VIEW`] or by [`RECEIVE_ORDERS`]. A
    /// reader with the receiving seam alone gets no draft and no freight
    /// bills. A missing notice is `Ok(None)`.
    pub async fn delivery_notice_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        notice_id: i64,
    ) -> Result<Option<DeliveryNotice>> {
        if notice_id < 1 {
            return Err(Error::NotFound);
        }
        let client = db.get().await?;
        let Some(company) = company_of(&**client, scope.tenant(), notice_id).await? else {
            return Ok(None);
        };
        let full = reader(&**client, scope, company).await?;
        let Some(mut notice) = get_notice(&**client, scope, company, notice_id).await? else {
            return Ok(None);
        };
        if !full {
            if notice.status == DeliveryStatus::Draft {
                return Ok(None);
            }
            notice.bills.clear();
        }
        Ok(Some(notice))
    }

    /// The notice a receipt may name, read on the caller's client (its own
    /// transaction included). [`VIEW`] or [`RECEIVE_ORDERS`]. Lines are by the
    /// order's current line; one the order no longer has is left out.
    pub async fn notice_for_receipt_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        notice_id: i64,
    ) -> Result<Option<NoticeForReceipt>> {
        reader(client, scope, company_id).await?;
        let Some(notice) = get_notice(client, scope, company_id, notice_id).await? else {
            return Ok(None);
        };
        Ok(Some(NoticeForReceipt {
            id: notice.id,
            notice_number: notice.notice_number,
            order_id: notice.order_id,
            status: notice.status,
            reference: notice.reference,
            lines: notice
                .lines
                .iter()
                .filter_map(|line| {
                    Some(NoticeLineForReceipt {
                        order_line_id: line.current_line_id?,
                        quantity: line.quantity,
                        arrived: line.arrived,
                        room: line.room,
                    })
                })
                .collect(),
        }))
    }

    /// The same read by the notice's id alone, for a page that starts a
    /// receipt from a notice.
    pub async fn notice_for_receipt(
        &self,
        db: &Db,
        scope: &Scope,
        notice_id: i64,
    ) -> Result<Option<NoticeForReceipt>> {
        let client = db.get().await?;
        let Some(company) = company_of(&**client, scope.tenant(), notice_id).await? else {
            return Ok(None);
        };
        self.notice_for_receipt_on(&**client, scope, company, notice_id)
            .await
    }

    /// Adds a posted receipt's accepted quantities to the notice it names and
    /// settles the order's notices. Participates in the
    /// caller's mutation transaction with the contract of
    /// [`Purchasing::record_receipt_in`]; lines of the order the notice does
    /// not announce are passed over. Capability [`RECEIVE_ORDERS`].
    pub async fn record_notice_receipt_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        notice_id: i64,
        lines: &[ReceiptLine],
    ) -> Result<Outcome<DeliveryNotice>> {
        apply(tx, scope, company_id, notice_id, lines, false).await
    }

    /// The reversal counterpart of [`Purchasing::record_notice_receipt_in`]:
    /// takes the quantities back.
    pub async fn reverse_notice_receipt_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        notice_id: i64,
        lines: &[ReceiptLine],
    ) -> Result<Outcome<DeliveryNotice>> {
        apply(tx, scope, company_id, notice_id, lines, true).await
    }
}

struct Arrived {
    line_id: i64,
    order_line_id: i64,
    before: Decimal,
    after: Decimal,
}

async fn apply(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    notice_id: i64,
    lines: &[ReceiptLine],
    reverse: bool,
) -> Result<Outcome<DeliveryNotice>> {
    if !order_changes::caller_transaction(tx, scope, company_id, RECEIVE_ORDERS).await? {
        return Ok(Outcome::CompanyArchived);
    }
    let tenant = scope.tenant();
    let Some(locked) = lock_notice(tx, tenant, notice_id, Some(company_id), None, None).await?
    else {
        return Ok(Outcome::Refused(Refusal::DeliveryNotFound));
    };
    if !locked.status.awaits_goods() && locked.status != DeliveryStatus::Received {
        // A rejected or cancelled notice has nothing received against it, so
        // a reversal has nothing to take back.
        if !reverse {
            return Ok(Outcome::Refused(transition_refusal(
                locked.status,
                "received",
            )));
        }
        return Ok(Outcome::Saved(
            get_notice(tx.sql(), scope, company_id, notice_id)
                .await?
                .ok_or(Error::Internal)?,
        ));
    }
    // A receipt line and a notice line meet on the order's current line, so
    // an amendment between the notice and the receipt, or between a receipt
    // and its reversal, does not lose the quantity.
    let current: HashMap<i64, i64> = tx
        .sql()
        .query(
            "SELECT line_id,current_line_id \
             FROM supply_chain_purchasing_notice_line_versions($1,$2,$3)",
            &[&tenant, &company_id, &locked.order_id],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let rows = tx
        .sql()
        .query(
            "SELECT id,order_line_id,quantity,received_quantity \
             FROM supply_chain_purchasing_delivery_notice_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND notice_id=$3 ORDER BY id",
            &[&tenant, &company_id, &notice_id],
        )
        .await?;
    let mut arrived = Vec::with_capacity(rows.len());
    for row in &rows {
        let order_line_id: i64 = row.try_get(1)?;
        let followed = current.get(&order_line_id);
        let before: Decimal = row.try_get(3)?;
        let moved: Decimal = lines
            .iter()
            .filter(|line| followed.is_some() && current.get(&line.line_id) == followed)
            .map(|line| line.quantity)
            .sum();
        arrived.push(Arrived {
            line_id: row.try_get(0)?,
            order_line_id,
            before,
            after: if reverse {
                (before - moved).max(Decimal::ZERO)
            } else {
                before + moved
            },
        });
    }
    arrived.retain(|line| line.after != line.before);
    if !arrived.is_empty() {
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                for line in &arrived {
                    sql.execute(
                        "UPDATE supply_chain_purchasing_delivery_notice_lines SET received_quantity=$4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company_id, &line.line_id, &line.after],
                    )
                    .await?;
                    changes.push(Change {
                        kind: "supply_chain.purchasing.delivery_notice_line".into(),
                        id: line.line_id,
                        old: json!({
                            "notice_id": notice_id, "order_line_id": line.order_line_id,
                            "received_quantity": line.before,
                        }),
                        new: json!({
                            "notice_id": notice_id, "order_line_id": line.order_line_id,
                            "received_quantity": line.after,
                        }),
                    });
                }
                sql.execute(
                    "UPDATE supply_chain_purchasing_delivery_notices SET \
                       version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company_id, &notice_id],
                )
                .await?;
                Ok(((), changes))
            })
        })
        .await?;
        settle(tx, scope, company_id, locked.order_id, reverse).await?;
    }
    Ok(Outcome::Saved(
        get_notice(tx.sql(), scope, company_id, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

struct Settled {
    notice_id: i64,
    from: DeliveryStatus,
    to: DeliveryStatus,
}

/// The one rule for a notice's status once goods move on its order. A line
/// has nothing to come when it arrived in full, or the order no longer has
/// it, has it filled, or is closed. A posting only closes; `reverse` also
/// reopens. The caller holds the company lock.
pub(crate) async fn settle(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    reverse: bool,
) -> Result<()> {
    let tenant = scope.tenant();
    let settled: Vec<Settled> = tx
        .sql()
        .query(
            "SELECT n.id,n.status,n.decided_at IS NOT NULL, \
                    sum(l.received_quantity)>0 AND bool_and( \
                      l.received_quantity>=l.quantity OR ol.id IS NULL \
                      OR ol.received_quantity>=ol.quantity OR o.status IN ('closed','cancelled')) \
             FROM supply_chain_purchasing_delivery_notices n \
             JOIN supply_chain_purchasing_orders o \
               ON (o.tenant_id,o.company_id,o.id)=(n.tenant_id,n.company_id,n.order_id) \
             JOIN supply_chain_purchasing_delivery_notice_lines l \
               ON (l.tenant_id,l.company_id,l.notice_id)=(n.tenant_id,n.company_id,n.id) \
             LEFT JOIN supply_chain_purchasing_notice_line_versions($1,$2,$3) v \
               ON v.line_id=l.order_line_id \
             LEFT JOIN supply_chain_purchasing_order_lines ol ON ol.id=v.current_line_id \
             WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.order_id=$3 \
               AND n.status IN ('submitted','accepted','received') \
             GROUP BY n.id ORDER BY n.id",
            &[&tenant, &company_id, &order_id],
        )
        .await?
        .iter()
        .map(|row| {
            let from = DeliveryStatus::parse(row.try_get(1)?).ok_or(Error::Internal)?;
            let to = match (row.try_get::<_, bool>(3)?, from) {
                (true, _) => DeliveryStatus::Received,
                (false, DeliveryStatus::Received) if reverse && row.try_get(2)? => {
                    DeliveryStatus::Accepted
                }
                (false, DeliveryStatus::Received) if reverse => DeliveryStatus::Submitted,
                (false, status) => status,
            };
            Ok(Settled {
                notice_id: row.try_get(0)?,
                from,
                to,
            })
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|notice| notice.from != notice.to)
        .collect();
    if settled.is_empty() {
        return Ok(());
    }
    let (actor, impersonator) = orders::actor(scope);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            for Settled {
                notice_id,
                from,
                to,
            } in settled
            {
                sql.execute(
                    "UPDATE supply_chain_purchasing_delivery_notices SET status=$4, \
                       version=version+1, updated_at=now() AT TIME ZONE 'UTC' \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company_id, &notice_id, &to.as_str()],
                )
                .await?;
                let event = sql
                    .query_one(
                        "INSERT INTO supply_chain_purchasing_delivery_notice_events(tenant_id,company_id,notice_id,from_status,to_status,actor_user_id,actor_impersonator_id,occurred_at) \
                         VALUES($1,$2,$3,$4,$5,$6,$7,now() AT TIME ZONE 'UTC') RETURNING id",
                        &[&tenant, &company_id, &notice_id, &from.as_str(), &to.as_str(), &actor, &impersonator],
                    )
                    .await?;
                changes.push(Change {
                    kind: "supply_chain.purchasing.delivery_notice_event".into(),
                    id: event.get(0),
                    old: json!({}),
                    new: json!({"notice_id": notice_id, "from_status": from.as_str(), "to_status": to.as_str()}),
                });
                changes.push(Change {
                    kind: "supply_chain.purchasing.delivery_notice".into(),
                    id: notice_id,
                    old: json!({"status": from.as_str()}),
                    new: json!({"status": to.as_str()}),
                });
            }
            Ok(((), changes))
        })
    })
    .await?;
    Ok(())
}
