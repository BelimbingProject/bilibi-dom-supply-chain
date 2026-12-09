//! The supplier and forwarder portal's side of Purchasing: who a signed-in
//! customer is in this Domain, and the reads and writes it may make.
//!
//! A customer is bound by what its `PortalScope` proves, never by a value in
//! the request: its affiliation company is matched against this tenant's
//! supplier rows and forwarder rows. Exactly one kind must match; none, both,
//! or a private individual with no company fails closed. Every query then
//! carries the tenant predicate *and* the bound party ids, and every write
//! repeats that binding inside its mutation transaction after locking the
//! buying company, so a changed affiliation or party row cannot slip between
//! the page's check and the write.
use crate::delivery_types::{
    DeliveryChanges, DeliveryNotice, NewDeliveryNotice, NewFreightBill,
};
use crate::{DeliveryQuery, Outcome, Purchasing};
use bilibi_database::{Db, Error, MutationTransaction, Result};
use bilibi_tenancy::{PortalScope, Scope};
use tokio_postgres::GenericClient;

/// One kind of party a customer signs in as, with every row of this tenant
/// that names its company. Several buying companies may each have a supplier
/// row for the same supplier company: they are one party with several ids.
#[derive(Clone, Debug)]
pub(crate) struct PartyRows {
    pub organisation: i64,
    pub ids: Vec<i64>,
    pub companies: Vec<i64>,
}

impl PartyRows {
    fn of(organisation: i64, rows: &[(i64, i64)]) -> Self {
        let mut ids: Vec<i64> = rows.iter().map(|(_, id)| *id).collect();
        let mut companies: Vec<i64> = rows.iter().map(|(company, _)| *company).collect();
        ids.sort_unstable();
        ids.dedup();
        companies.sort_unstable();
        companies.dedup();
        Self {
            organisation,
            ids,
            companies,
        }
    }
}

pub(crate) enum PortalParty {
    Supplier(PartyRows),
    Forwarder(PartyRows),
}

async fn rows(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    organisation: i64,
    table: &str,
) -> Result<Vec<(i64, i64)>> {
    Ok(client
        .query(
            &format!(
                "SELECT company_id,id FROM supply_chain_purchasing_{table} \
                 WHERE tenant_id=$1 AND party_kind='company' AND party_id=$2 ORDER BY id"
            ),
            &[&tenant, &organisation],
        )
        .await?
        .iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect::<Result<Vec<_>>>()?)
}

/// The one party this customer is. A customer with no company, no matching
/// row, or a company that is both supplier and forwarder is refused.
pub(crate) async fn party(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
) -> Result<PortalParty> {
    let Some(organisation) = portal.organisation().map(|id| id.get()) else {
        return Err(Error::Forbidden);
    };
    let tenant = portal.scope().tenant();
    let suppliers = rows(client, tenant, organisation, "suppliers").await?;
    let forwarders = rows(client, tenant, organisation, "forwarders").await?;
    match (suppliers.is_empty(), forwarders.is_empty()) {
        (false, true) => Ok(PortalParty::Supplier(PartyRows::of(
            organisation,
            &suppliers,
        ))),
        (true, false) => Ok(PortalParty::Forwarder(PartyRows::of(
            organisation,
            &forwarders,
        ))),
        _ => Err(Error::Forbidden),
    }
}

pub(crate) async fn supplier(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
) -> Result<PartyRows> {
    match party(client, portal).await? {
        PortalParty::Supplier(party) => Ok(party),
        PortalParty::Forwarder(_) => Err(Error::Forbidden),
    }
}

pub(crate) async fn forwarder(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
) -> Result<PartyRows> {
    match party(client, portal).await? {
        PortalParty::Forwarder(party) => Ok(party),
        PortalParty::Supplier(_) => Err(Error::Forbidden),
    }
}

fn actor(portal: &PortalScope) -> (i64, Option<i64>) {
    (portal.scope().user(), None)
}

/// The supplier's own open purchase orders (sent or partially received),
/// across every buying company that keeps a supplier row for it.
pub(crate) async fn supplier_orders(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
) -> Result<Vec<crate::Order>> {
    let tenant = portal.scope().tenant();
    let mut orders = Vec::new();
    for (company, supplier) in party
        .companies
        .iter()
        .flat_map(|company| party.ids.iter().map(move |supplier| (*company, *supplier)))
    {
        for status in [
            crate::OrderStatus::Sent,
            crate::OrderStatus::PartiallyReceived,
        ] {
            let query = crate::OrderQuery {
                status: Some(status),
                supplier_id: Some(supplier),
                limit: crate::MAX_LIMIT,
            };
            orders.extend(crate::orders::list(client, tenant, company, query).await?);
        }
    }
    orders.sort_by_key(|order| std::cmp::Reverse((order.inserted_at, order.id)));
    orders.dedup_by_key(|order| order.id);
    Ok(orders)
}

/// One open order of the supplier's, or `None` for any order it is not bound
/// to (another supplier's, another company's, another tenant's).
pub(crate) async fn supplier_order(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    order_id: i64,
) -> Result<Option<crate::Order>> {
    let tenant = portal.scope().tenant();
    let Some(company) = crate::orders::company_of(client, tenant, order_id).await? else {
        return Ok(None);
    };
    if !party.companies.contains(&company) {
        return Ok(None);
    }
    let Some(order) = crate::orders::get(client, tenant, company, order_id).await? else {
        return Ok(None);
    };
    if !party.ids.contains(&order.supplier_id) {
        return Ok(None);
    }
    Ok(Some(order))
}

async fn notices(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    column: &str,
    ids: &[i64],
    limit: i64,
) -> Result<Vec<DeliveryNotice>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut notices = client
        .query(
            &format!(
                "{} WHERE n.tenant_id=$1 AND n.{column} = ANY($2) ORDER BY n.notice_number DESC LIMIT $3",
                crate::delivery::NOTICE_SELECT
            ),
            &[&tenant, &ids, &limit],
        )
        .await?
        .iter()
        .map(crate::delivery::notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::delivery::load_notice_details(client, tenant, &mut notices).await?;
    Ok(notices)
}

pub(crate) async fn supplier_notices(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    limit: i64,
) -> Result<Vec<DeliveryNotice>> {
    notices(
        client,
        portal.scope().tenant(),
        "supplier_id",
        &party.ids,
        limit,
    )
    .await
}

pub(crate) async fn forwarder_notices(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    limit: i64,
) -> Result<Vec<DeliveryNotice>> {
    notices(
        client,
        portal.scope().tenant(),
        "forwarder_id",
        &party.ids,
        limit,
    )
    .await
}

async fn notice(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    column: &str,
    ids: &[i64],
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    let mut notices = client
        .query(
            &format!(
                "{} WHERE n.tenant_id=$1 AND n.{column} = ANY($2) AND n.id=$3",
                crate::delivery::NOTICE_SELECT
            ),
            &[&tenant, &ids, &notice_id],
        )
        .await?
        .iter()
        .map(crate::delivery::notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::delivery::load_notice_details(client, tenant, &mut notices).await?;
    Ok(notices.pop())
}

pub(crate) async fn supplier_notice(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    notice(
        client,
        portal.scope().tenant(),
        "supplier_id",
        &party.ids,
        notice_id,
    )
    .await
}

pub(crate) async fn forwarder_notice(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    notice(
        client,
        portal.scope().tenant(),
        "forwarder_id",
        &party.ids,
        notice_id,
    )
    .await
}

pub(crate) async fn forwarder_bills(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    limit: i64,
) -> Result<Vec<crate::FreightBill>> {
    let tenant = portal.scope().tenant();
    let mut bills = client
        .query(
            &format!(
                "{} WHERE b.tenant_id=$1 AND b.forwarder_id = ANY($2) ORDER BY b.bill_number DESC LIMIT $3",
                crate::freight::BILL_SELECT
            ),
            &[&tenant, &party.ids, &limit],
        )
        .await?
        .iter()
        .map(crate::freight::from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::freight::load_events(client, tenant, &mut bills).await?;
    Ok(bills)
}

/// Opens this customer's mutation transaction: its own audit attribution,
/// never an actor id from the request.
pub(crate) async fn begin<'c>(
    facade: &Purchasing,
    client: &'c mut tokio_postgres::Client,
    portal: &PortalScope,
    action: &str,
) -> Result<MutationTransaction<'c>> {
    facade
        .mutations
        .begin(client, portal.mutation_context(action))
        .await
}

/// Repeats the binding inside the write's transaction, after its company row
/// is locked, and answers the party kind the caller expected.
pub(crate) async fn recheck(
    tx: &MutationTransaction<'_>,
    portal: &PortalScope,
    supplier: bool,
) -> Result<PartyRows> {
    let party = party(tx.sql(), portal).await?;
    match (party, supplier) {
        (PortalParty::Supplier(rows), true) | (PortalParty::Forwarder(rows), false) => Ok(rows),
        _ => Err(Error::Forbidden),
    }
}

/// Locks the buying company a portal row belongs to: the same serialization
/// staff writes take, and an archived company is refused. The customer has no
/// desk there, so this is the tenant-scoped form of `require_writable`.
pub(crate) async fn writable(
    tx: &MutationTransaction<'_>,
    portal: &PortalScope,
    company_id: i64,
) -> Result<bool> {
    match bilibi_company::require_writable_in(tx.sql(), portal.scope().tenant(), company_id, true)
        .await
    {
        Ok(_) => Ok(true),
        Err(bilibi_company::WriteError::Archived) => Ok(false),
        Err(bilibi_company::WriteError::NotFound) => Err(Error::NotFound),
        Err(bilibi_company::WriteError::Access(error)) => Err(error),
        Err(_) => Err(Error::Internal),
    }
}

pub(crate) async fn create_supplier_notice(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    input: &NewDeliveryNotice,
) -> Result<Outcome<DeliveryNotice>> {
    let client = db.get_mut().await?;
    let mut tx = begin(facade, client, portal, "supply_chain.purchasing.notice.create").await?;
    let party = recheck(&tx, portal, true).await?;
    let Some(company) = crate::orders::company_of(tx.sql(), portal.scope().tenant(), input.order_id)
        .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if !party.companies.contains(&company) {
        tx.rollback().await?;
        return Err(Error::NotFound);
    }
    let supplier_id = tx
        .sql()
        .query_opt(
            "SELECT supplier_id FROM supply_chain_purchasing_orders WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&portal.scope().tenant(), &company, &input.order_id],
        )
        .await?
        .map(|row| row.get::<_, i64>(0))
        .filter(|supplier| party.ids.contains(supplier));
    let Some(supplier_id) = supplier_id else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if !writable(&tx, portal, company).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let outcome =
        crate::delivery::create_notice(&mut tx, portal.scope().tenant(), company, supplier_id, actor(portal), input)
            .await?;
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

/// Locks one of the supplier's own notices and its company, then runs `body`.
async fn supplier_notice_write<T, F>(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    notice_id: i64,
    action: &str,
    body: F,
) -> Result<Outcome<T>>
where
    F: for<'a> FnOnce(
        &'a mut MutationTransaction<'a>,
        &'a crate::delivery::LockedNotice,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Outcome<T>>> + Send + 'a>>,
{
    let client = db.get_mut().await?;
    let mut tx = begin(facade, client, portal, action).await?;
    let party = recheck(&tx, portal, true).await?;
    let Some(locked) =
        crate::delivery::lock_notice(&mut tx, portal.scope().tenant(), notice_id, None, Some(&party.ids), None)
            .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if !writable(&tx, portal, locked.company_id).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let outcome = body(&mut tx, &locked).await?;
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

pub(crate) async fn update_supplier_notice(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    notice_id: i64,
    changes: &DeliveryChanges,
) -> Result<Outcome<DeliveryNotice>> {
    supplier_notice_write(
        facade,
        db,
        portal,
        notice_id,
        "supply_chain.purchasing.notice.update",
        |tx, locked| {
            Box::pin(async move {
                crate::delivery::update_notice(tx, portal.scope().tenant(), notice_id, locked, changes)
                    .await
            })
        },
    )
    .await
}

pub(crate) async fn submit_supplier_notice(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    notice_id: i64,
) -> Result<Outcome<DeliveryNotice>> {
    supplier_notice_write(
        facade,
        db,
        portal,
        notice_id,
        "supply_chain.purchasing.notice.submit",
        |tx, locked| {
            Box::pin(async move {
                let outcome = crate::delivery::submit_notice(
                    tx,
                    portal.scope().tenant(),
                    notice_id,
                    locked,
                    actor(portal),
                )
                .await?;
                if let Outcome::Saved(notice) = &outcome {
                    let holders = bilibi_authz::holders(
                        tx.sql(),
                        portal.scope().tenant(),
                        crate::APPROVE_ORDERS,
                        50,
                    )
                    .await?;
                    facade
                        .notifications
                        .notify(
                            tx,
                            portal.scope(),
                            &holders,
                            &bilibi_notifications::Notice::new(format!(
                                "Delivery notice {} was submitted.",
                                notice.notice_number
                            ))
                            .url("/supply-chain/delivery-notices"),
                        )
                        .await?;
                }
                Ok(outcome)
            })
        },
    )
    .await
}

pub(crate) async fn cancel_supplier_notice(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    notice_id: i64,
) -> Result<Outcome<DeliveryNotice>> {
    supplier_notice_write(
        facade,
        db,
        portal,
        notice_id,
        "supply_chain.purchasing.notice.cancel",
        |tx, locked| {
            Box::pin(async move {
                crate::delivery::cancel_notice(tx, portal.scope().tenant(), notice_id, locked, actor(portal))
                    .await
            })
        },
    )
    .await
}

pub(crate) async fn set_delivery_note(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    notice_id: i64,
    asset_id: Option<i64>,
) -> Result<Outcome<DeliveryNotice>> {
    supplier_notice_write(
        facade,
        db,
        portal,
        notice_id,
        "supply_chain.purchasing.notice.delivery_note",
        |tx, locked| {
            Box::pin(async move {
                crate::delivery::set_delivery_note(tx, portal.scope().tenant(), notice_id, locked, asset_id)
                    .await
            })
        },
    )
    .await
}

pub(crate) async fn create_forwarder_bill(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    input: &NewFreightBill,
) -> Result<Outcome<crate::FreightBill>> {
    let client = db.get_mut().await?;
    let mut tx = begin(facade, client, portal, "supply_chain.purchasing.freight_bill.create").await?;
    let party = recheck(&tx, portal, false).await?;
    let Some(locked) =
        crate::delivery::lock_notice(&mut tx, portal.scope().tenant(), input.notice_id, None, None, Some(&party.ids))
            .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if locked.forwarder_id.is_none_or(|id| !party.ids.contains(&id)) {
        tx.rollback().await?;
        return Err(Error::NotFound);
    }
    if !writable(&tx, portal, locked.company_id).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let outcome = crate::freight::create(
        &mut tx,
        portal.scope().tenant(),
        locked.company_id,
        locked.forwarder_id.unwrap_or_default(),
        actor(portal),
        input,
    )
    .await?;
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

async fn forwarder_bill_write<T, F>(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    bill_id: i64,
    action: &str,
    body: F,
) -> Result<Outcome<T>>
where
    F: for<'a> FnOnce(
        &'a mut MutationTransaction<'a>,
        &'a crate::freight::LockedBill,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Outcome<T>>> + Send + 'a>>,
{
    let client = db.get_mut().await?;
    let mut tx = begin(facade, client, portal, action).await?;
    let party = recheck(&tx, portal, false).await?;
    let Some(locked) =
        crate::freight::lock(&mut tx, portal.scope().tenant(), bill_id, None, Some(&party.ids)).await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if !writable(&tx, portal, locked.company_id).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let outcome = body(&mut tx, &locked).await?;
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

pub(crate) async fn update_forwarder_bill(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    bill_id: i64,
    changes: &crate::FreightChanges,
) -> Result<Outcome<crate::FreightBill>> {
    forwarder_bill_write(
        facade,
        db,
        portal,
        bill_id,
        "supply_chain.purchasing.freight_bill.update",
        |tx, locked| {
            Box::pin(async move {
                crate::freight::update(tx, portal.scope().tenant(), bill_id, locked, changes).await
            })
        },
    )
    .await
}

pub(crate) async fn submit_forwarder_bill(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    bill_id: i64,
) -> Result<Outcome<crate::FreightBill>> {
    forwarder_bill_write(
        facade,
        db,
        portal,
        bill_id,
        "supply_chain.purchasing.freight_bill.submit",
        |tx, locked| {
            Box::pin(async move {
                let outcome = crate::freight::submit(
                    tx,
                    portal.scope().tenant(),
                    bill_id,
                    locked,
                    actor(portal),
                )
                .await?;
                if let Outcome::Saved(bill) = &outcome {
                    let holders = bilibi_authz::holders(
                        tx.sql(),
                        portal.scope().tenant(),
                        crate::APPROVE_ORDERS,
                        50,
                    )
                    .await?;
                    facade
                        .notifications
                        .notify(
                            tx,
                            portal.scope(),
                            &holders,
                            &bilibi_notifications::Notice::new(format!(
                                "Freight bill {} was submitted.",
                                bill.bill_number
                            ))
                            .url("/supply-chain/delivery-notices"),
                        )
                        .await?;
                }
                Ok(outcome)
            })
        },
    )
    .await
}

/// The staff list's filter, shared with the portal's own bounded reads.
pub(crate) fn query(status: Option<&str>, order_id: Option<i64>) -> DeliveryQuery {
    DeliveryQuery {
        status: status.and_then(crate::DeliveryStatus::parse),
        order_id,
        limit: crate::DEFAULT_LIMIT,
    }
}

/// The scope a portal write is attributed to; exposed for the facade's
/// notification step.
pub(crate) fn scope(portal: &PortalScope) -> &Scope {
    portal.scope()
}
