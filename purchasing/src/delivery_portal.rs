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
use crate::delivery_types::{DeliveryChanges, DeliveryNotice, NewDeliveryNotice, NewFreightBill};
use crate::{Outcome, Purchasing};
use bilibi_database::{Db, Error, MutationTransaction, Result};
use bilibi_tenancy::PortalScope;
use tokio_postgres::GenericClient;

/// One kind of party a customer signs in as, with every row of this tenant
/// that names its company. Several buying companies may each have a supplier
/// row for the same supplier company: they are one party with several ids.
#[derive(Clone, Debug)]
pub(crate) struct PartyRows {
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
        let _ = organisation;
        Self { ids, companies }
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
    client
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
        .collect::<Result<Vec<_>>>()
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

pub(crate) struct BuyerLabel {
    pub name: String,
    pub number: Option<i64>,
}

pub(crate) async fn buyers(
    facade: &Purchasing,
    db: &Db,
    portal: &PortalScope,
    bills: bool,
) -> Result<std::collections::HashMap<i64, BuyerLabel>> {
    let client = db.get().await?;
    let capability = if bills {
        crate::contributions::PORTAL_FORWARDER_VIEW
    } else {
        crate::contributions::PORTAL_SUPPLIER_VIEW
    };
    let live = reprove(facade, &**client, portal, capability).await?;
    let party = if bills {
        forwarder(&**client, &live).await?
    } else {
        supplier(&**client, &live).await?
    };
    let records = if bills {
        "SELECT company_id FROM supply_chain_purchasing_delivery_notices WHERE tenant_id=$1 AND forwarder_id=ANY($2)
         UNION
         SELECT company_id FROM supply_chain_purchasing_freight_bills WHERE tenant_id=$1 AND forwarder_id=ANY($2)"
    } else {
        "SELECT company_id FROM supply_chain_purchasing_orders WHERE tenant_id=$1 AND supplier_id=ANY($2)
           AND NOT opening AND status IN ('sent','partially_received')
         UNION
         SELECT company_id FROM supply_chain_purchasing_delivery_notices WHERE tenant_id=$1 AND supplier_id=ANY($2)"
    };
    client
        .query(
            &format!(
                "SELECT id,name,number FROM (SELECT c.id,c.name,count(*) OVER () AS buyers, \
                    CASE WHEN count(*) OVER (PARTITION BY c.name)>1 THEN \
                        row_number() OVER (PARTITION BY c.name ORDER BY c.id) END AS number \
                    FROM companies c JOIN ({records}) records ON records.company_id=c.id \
                    WHERE c.tenant_id=$1) buyers WHERE buyers.buyers>1"
            ),
            &[&live.scope().tenant(), &party.ids],
        )
        .await?
        .iter()
        .map(|row| {
            Ok((
                row.try_get(0)?,
                BuyerLabel {
                    name: row.try_get(1)?,
                    number: row.try_get(2)?,
                },
            ))
        })
        .collect()
}

fn actor(portal: &PortalScope) -> (i64, Option<i64>) {
    (portal.scope().user(), None)
}

/// The order statuses the supplier portal shows: an open order is one the
/// supplier can still ship against, so an opening order is left out.
const OPEN: [crate::OrderStatus; 2] = [
    crate::OrderStatus::Sent,
    crate::OrderStatus::PartiallyReceived,
];

/// The supplier's own open purchase orders (sent or partially received),
/// across every buying company that keeps a supplier row for it.
pub(crate) async fn supplier_orders(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
) -> Result<Vec<crate::Order>> {
    let mut orders = Vec::new();
    for company in &party.companies {
        for supplier in &party.ids {
            for status in OPEN {
                let query = crate::OrderQuery {
                    status: Some(status),
                    supplier_id: Some(*supplier),
                    limit: crate::MAX_LIMIT,
                };
                orders.extend(
                    crate::orders::list_non_opening(client, portal.scope(), *company, query)
                        .await?,
                );
            }
        }
    }
    orders.sort_by_key(|order| std::cmp::Reverse((order.inserted_at, order.id)));
    orders.dedup_by_key(|order| order.id);
    Ok(orders)
}

async fn notices(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    forwarder: bool,
    ids: &[i64],
    limit: i64,
) -> Result<Vec<DeliveryNotice>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let column = if forwarder {
        "forwarder_id"
    } else {
        "supplier_id"
    };
    let mut notices = client
        .query(
            &format!(
                "{} WHERE n.tenant_id=$1 AND n.{column} = ANY($2) ORDER BY n.notice_number DESC LIMIT $3",
                crate::delivery::NOTICE_SELECT
            ),
            &[&portal.scope().tenant(), &ids, &limit],
        )
        .await?
        .iter()
        .map(crate::delivery::notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::delivery::load_notice_details(
        client,
        portal.scope(),
        &mut notices,
        true,
        forwarder.then_some(ids),
    )
    .await?;
    Ok(notices)
}

pub(crate) async fn supplier_notices(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    limit: i64,
) -> Result<Vec<DeliveryNotice>> {
    notices(client, portal, false, &party.ids, limit).await
}

pub(crate) async fn forwarder_notices(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    limit: i64,
) -> Result<Vec<DeliveryNotice>> {
    notices(client, portal, true, &party.ids, limit).await
}

async fn notice(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    ids: &[i64],
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    let mut notices = client
        .query(
            &format!(
                "{} WHERE n.tenant_id=$1 AND n.supplier_id = ANY($2) AND n.id=$3",
                crate::delivery::NOTICE_SELECT
            ),
            &[&portal.scope().tenant(), &ids, &notice_id],
        )
        .await?
        .iter()
        .map(crate::delivery::notice_from_row)
        .collect::<Result<Vec<_>>>()?;
    crate::delivery::load_notice_details(client, portal.scope(), &mut notices, true, None).await?;
    Ok(notices.pop())
}

pub(crate) async fn supplier_notice(
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    party: &PartyRows,
    notice_id: i64,
) -> Result<Option<DeliveryNotice>> {
    notice(client, portal, &party.ids, notice_id).await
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
    crate::freight::complete(client, portal.scope(), &mut bills).await?;
    Ok(bills)
}

/// Holds the portal authorization and record reads in one snapshot. Authz
/// records its decision on this connection, so the transaction permits that
/// log write even though Purchasing only reads here.
pub(crate) async fn read_snapshot<'a>(
    facade: &Purchasing,
    db: &'a mut Db,
    portal: &PortalScope,
    capability: &str,
) -> Result<(tokio_postgres::Transaction<'a>, PortalScope)> {
    let client = db.get_mut_to_read().await?;
    let snapshot = (**client)
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await?;
    match reprove(facade, &snapshot, portal, capability).await {
        Ok(live) => Ok((snapshot, live)),
        Err(Error::Forbidden) => {
            snapshot.commit().await?;
            Err(Error::Forbidden)
        }
        Err(error) => Err(error),
    }
}

/// Reproves the customer's live account standing and organisation affiliation
/// before checking a portal capability, so a stale session cannot act after
/// deactivation, de-privileging or re-affiliation.
pub(crate) async fn reprove(
    facade: &Purchasing,
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    capability: &str,
) -> Result<PortalScope> {
    let live = PortalScope::seal(
        facade
            .authentication
            .reprove(client, portal.scope())
            .await?,
    )?;
    bilibi_authz::authorize_portal(client, &live, capability).await?;
    Ok(live)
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

/// Reproves the customer's live account standing, checks the portal
/// capability, and resolves the expected party kind on the same client.
async fn recheck_live(
    facade: &Purchasing,
    client: &(impl GenericClient + Sync),
    portal: &PortalScope,
    supplier: bool,
) -> Result<(PortalScope, PartyRows)> {
    let capability = if supplier {
        crate::contributions::PORTAL_SUPPLIER_MANAGE
    } else {
        crate::contributions::PORTAL_FORWARDER_MANAGE
    };
    let live = reprove(facade, client, portal, capability).await?;
    let rows = match (party(client, &live).await?, supplier) {
        (PortalParty::Supplier(rows), true) | (PortalParty::Forwarder(rows), false) => rows,
        _ => return Err(Error::Forbidden),
    };
    Ok((live, rows))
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
    let (live, party) = recheck_live(facade, &**client, portal, true).await?;
    let mut tx = begin(
        facade,
        client,
        &live,
        "supply_chain.purchasing.notice.create",
    )
    .await?;
    let Some(company) =
        crate::orders::company_of(tx.sql(), live.scope().tenant(), input.order_id).await?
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
            "SELECT supplier_id FROM supply_chain_purchasing_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
               AND status IN ('sent','partially_received') AND NOT opening",
            &[&live.scope().tenant(), &company, &input.order_id],
        )
        .await?
        .map(|row| row.get::<_, i64>(0))
        .filter(|supplier| party.ids.contains(supplier));
    let Some(supplier_id) = supplier_id else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if !writable(&tx, &live, company).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let (live, party) = recheck_live(facade, tx.sql(), &live, true).await?;
    if !party.companies.contains(&company) || !party.ids.contains(&supplier_id) {
        tx.rollback().await?;
        return Err(Error::NotFound);
    }
    let outcome = crate::delivery::create_notice(
        &mut tx,
        live.scope(),
        company,
        supplier_id,
        actor(&live),
        input,
    )
    .await?;
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

pub(crate) async fn create_forwarder_bill(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    input: &NewFreightBill,
) -> Result<Outcome<crate::FreightBill>> {
    let client = db.get_mut().await?;
    let (live, party) = recheck_live(facade, &**client, portal, false).await?;
    let mut tx = begin(
        facade,
        client,
        &live,
        "supply_chain.purchasing.freight_bill.create",
    )
    .await?;
    let Some(locked) = crate::delivery::lock_notice(
        &mut tx,
        live.scope().tenant(),
        input.notice_id,
        None,
        None,
        Some(&party.ids),
    )
    .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if locked
        .forwarder_id
        .is_none_or(|id| !party.ids.contains(&id))
    {
        tx.rollback().await?;
        return Err(Error::NotFound);
    }
    if !writable(&tx, &live, locked.company_id).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let (live, party) = recheck_live(facade, tx.sql(), &live, false).await?;
    let Some(forwarder_id) = locked.forwarder_id.filter(|id| party.ids.contains(id)) else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    let outcome = crate::freight::create(
        &mut tx,
        live.scope(),
        locked.company_id,
        forwarder_id,
        actor(&live),
        input,
    )
    .await?;
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

pub(crate) enum NoticeAction<'a> {
    Update(&'a DeliveryChanges),
    Submit(&'a DeliveryChanges),
    Cancel,
    Document(crate::DeliveryDocumentKind, &'a str),
}

impl NoticeAction<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::Update(_) => "supply_chain.purchasing.notice.update",
            Self::Submit(_) => "supply_chain.purchasing.notice.submit",
            Self::Cancel => "supply_chain.purchasing.notice.cancel",
            Self::Document(..) => "supply_chain.purchasing.notice.document",
        }
    }
}

/// Locks one of the supplier's own notices and its company, runs the action,
/// and commits only a saved outcome.
pub(crate) async fn supplier_notice_write(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    notice_id: i64,
    action: NoticeAction<'_>,
) -> Result<Outcome<DeliveryNotice>> {
    let client = db.get_mut().await?;
    let name = action.name();
    let live = reprove(
        facade,
        &**client,
        portal,
        crate::contributions::PORTAL_SUPPLIER_MANAGE,
    )
    .await?;
    let mut tx = begin(facade, client, &live, name).await?;
    let (company, _, _) =
        crate::delivery_documents::supplier_binding(tx.sql(), &live, notice_id).await?;
    if !writable(&tx, &live, company).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let live = reprove(
        facade,
        tx.sql(),
        &live,
        crate::contributions::PORTAL_SUPPLIER_MANAGE,
    )
    .await?;
    let (bound_company, supplier_id, _) =
        crate::delivery_documents::supplier_binding(tx.sql(), &live, notice_id).await?;
    if bound_company != company {
        tx.rollback().await?;
        return Err(Error::NotFound);
    }
    let Some(locked) = crate::delivery::lock_notice(
        &mut tx,
        live.scope().tenant(),
        notice_id,
        Some(company),
        Some(&[supplier_id]),
        None,
    )
    .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    let portal = &live;
    let outcome = match action {
        NoticeAction::Update(changes) => {
            crate::delivery_writes::update_notice(
                &mut tx,
                portal.scope(),
                notice_id,
                &locked,
                changes,
                None,
            )
            .await?
        }
        NoticeAction::Submit(changes) => {
            let outcome = crate::delivery_writes::update_notice(
                &mut tx,
                portal.scope(),
                notice_id,
                &locked,
                changes,
                Some(actor(portal)),
            )
            .await?;
            if let Outcome::Saved(notice) = &outcome {
                if let Some(refusal) = crate::delivery_documents::submit_documents(
                    facade,
                    &mut tx,
                    portal.scope(),
                    notice,
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok(Outcome::Refused(refusal));
                }

                notify_approvers(
                    facade,
                    &mut tx,
                    portal,
                    company,
                    format!("Delivery notice {} was submitted.", notice.notice_number),
                )
                .await?;
            }
            outcome
        }
        NoticeAction::Cancel => {
            crate::delivery_writes::cancel_notice(
                &mut tx,
                portal.scope(),
                notice_id,
                &locked,
                actor(portal),
            )
            .await?
        }
        NoticeAction::Document(kind, attachment) => {
            crate::delivery_documents::set_document(
                facade,
                &mut tx,
                portal.scope(),
                notice_id,
                &locked,
                kind,
                attachment,
            )
            .await?
        }
    };
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

pub(crate) enum BillAction<'a> {
    Update(&'a crate::FreightChanges),
    Submit(&'a crate::FreightChanges),
}

impl BillAction<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::Update(_) => "supply_chain.purchasing.freight_bill.update",
            Self::Submit(_) => "supply_chain.purchasing.freight_bill.submit",
        }
    }
}

pub(crate) async fn forwarder_bill_write(
    facade: &Purchasing,
    db: &mut Db,
    portal: &PortalScope,
    bill_id: i64,
    action: BillAction<'_>,
) -> Result<Outcome<crate::FreightBill>> {
    let client = db.get_mut().await?;
    let name = action.name();
    let (live, party) = recheck_live(facade, &**client, portal, false).await?;
    let mut tx = begin(facade, client, &live, name).await?;
    let Some(locked) = crate::freight::lock(
        &mut tx,
        live.scope().tenant(),
        bill_id,
        None,
        Some(&party.ids),
    )
    .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    if !writable(&tx, &live, locked.company_id).await? {
        tx.rollback().await?;
        return Ok(Outcome::CompanyArchived);
    }
    let (live, party) = recheck_live(facade, tx.sql(), &live, false).await?;
    let Some(locked) = crate::freight::lock(
        &mut tx,
        live.scope().tenant(),
        bill_id,
        Some(locked.company_id),
        Some(&party.ids),
    )
    .await?
    else {
        tx.rollback().await?;
        return Err(Error::NotFound);
    };
    let portal = &live;
    let outcome = match action {
        BillAction::Update(changes) => {
            crate::freight::update(&mut tx, portal.scope(), bill_id, &locked, changes, None).await?
        }
        BillAction::Submit(changes) => {
            let outcome = crate::freight::update(
                &mut tx,
                portal.scope(),
                bill_id,
                &locked,
                changes,
                Some(actor(portal)),
            )
            .await?;
            if let Outcome::Saved(bill) = &outcome {
                notify_approvers(
                    facade,
                    &mut tx,
                    portal,
                    locked.company_id,
                    format!("Freight bill {} was submitted.", bill.bill_number),
                )
                .await?;
            }
            outcome
        }
    };
    crate::finish(tx, &outcome).await?;
    Ok(outcome)
}

/// Tells the buying company's order approvers.
async fn notify_approvers(
    facade: &Purchasing,
    tx: &mut MutationTransaction<'_>,
    portal: &PortalScope,
    company: i64,
    title: String,
) -> Result<()> {
    let scope = portal.scope();
    let people = crate::approvals::approvers(
        &facade.authentication,
        tx,
        scope,
        company,
        crate::APPROVE_ORDERS,
    )
    .await?;
    let recipients = facade.notifications.eligible(tx, &people).await?;
    if !recipients.is_empty() {
        facade
            .notifications
            .notify(
                tx,
                scope,
                &recipients,
                &bilibi_notifications::Notice::new(title).url("/supply-chain/delivery-notices"),
            )
            .await?;
    }
    Ok(())
}
