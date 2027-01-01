//! What Purchasing tells others when a supplier submits a delivery notice:
//! one durable `delivery_notice_submitted` event, and a notification to the
//! buying company's receiving team and order approvers. Both are recorded on
//! the submission's own mutation, so they commit with it or not at all.
use crate::contributions::DELIVERIES_PATH;
use crate::{DeliveryNotice, Purchasing, APPROVE_ORDERS};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_events::NewEvent;
use bilibi_notifications::{Notice, MAX_RECIPIENTS};
use bilibi_tenancy::PortalScope;
use serde_json::{json, Value};

pub(crate) const SUBMITTED: &str = "supply_chain/purchasing.delivery_notice_submitted";

/// The lines one event names, so a notice of any length stays inside Base's
/// payload bound; `line_count` always says how many the notice has.
const LINES: usize = 40;
/// The characters of a line's description one event carries.
const DESCRIPTION: usize = 120;

/// The notice's own staff address, which a notification or another module's
/// card links to.
pub fn notice_path(notice_id: i64) -> String {
    format!("{DELIVERIES_PATH}/{notice_id}")
}

fn payload(
    notice: &DeliveryNotice,
    submitted_at: &str,
    party: (Option<String>, Option<i64>),
) -> Value {
    let lines: Vec<Value> = notice
        .lines
        .iter()
        .take(LINES)
        .map(|line| {
            json!({
                "order_line_id": line.current_line_id.unwrap_or(line.order_line_id),
                "line_number": line.line_number,
                "item_ref": line.item_ref,
                "description": line.description.chars().take(DESCRIPTION).collect::<String>(),
                "unit": line.unit,
                "quantity": line.quantity.normalize().to_string(),
            })
        })
        .collect();
    json!({
        "company_id": notice.company_id,
        "notice_id": notice.id,
        "notice_number": notice.notice_number,
        "url": notice_path(notice.id),
        "order_id": notice.order_id,
        "order_number": notice.order_number,
        "supplier_id": notice.supplier_id,
        "supplier_party_kind": party.0,
        "supplier_party_id": party.1,
        "supplier_code": notice.supplier_code,
        "supplier_name": notice.supplier_name,
        "delivery_order_number": notice.reference,
        "expected_on": notice.expected_on,
        "notes": notice.notes,
        "submitted_at": submitted_at,
        "documents": notice.documents.keys().map(|kind| kind.as_str()).collect::<Vec<_>>(),
        "line_count": notice.lines.len(),
        "lines": lines,
    })
}

/// Records the event and tells the staff who act on the notice. `notice` is
/// the notice as just submitted, read on this transaction.
pub(crate) async fn submitted(
    facade: &Purchasing,
    tx: &mut MutationTransaction<'_>,
    portal: &PortalScope,
    notice: &DeliveryNotice,
) -> Result<()> {
    let row = tx
        .sql()
        .query_one(
            "SELECT to_char(n.submitted_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),s.party_kind,s.party_id \
             FROM supply_chain_purchasing_delivery_notices n \
             JOIN supply_chain_purchasing_suppliers s \
               ON (s.tenant_id,s.company_id,s.id)=(n.tenant_id,n.company_id,n.supplier_id) \
             WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3",
            &[&portal.scope().tenant(), &notice.company_id, &notice.id],
        )
        .await?;
    let submitted_at: Option<String> = row.try_get(0)?;
    // A notice is submitted once: it never returns to draft, so the key is
    // the notice and a second record under it would be a different fact.
    facade
        .events
        .record(
            tx,
            NewEvent {
                name: SUBMITTED,
                subject: &format!("delivery_notice:{}", notice.id),
                key: &format!("{SUBMITTED}:{}:{}", notice.company_id, notice.id),
                payload: payload(
                    notice,
                    &submitted_at.ok_or(Error::Internal)?,
                    (row.try_get(1)?, row.try_get(2)?),
                ),
            },
        )
        .await?;

    let mut people = crate::approvals::receivers(
        &facade.authentication,
        tx,
        portal.scope(),
        notice.company_id,
    )
    .await?;
    people.extend(approvers(facade, tx, portal, notice.company_id).await?);
    let mut body = notice.supplier_name.clone();
    if let Some(number) = &notice.reference {
        body.push_str(&format!(" · Delivery order {number}"));
    }
    body.push_str(&format!(" · PO #{}", notice.order_number));
    tell(
        facade,
        tx,
        portal,
        &mut people,
        Notice::new(format!(
            "Delivery notice {} was submitted.",
            notice.notice_number
        ))
        .kind("supply_chain.purchasing.delivery_notice")
        .body(body)
        .url(notice_path(notice.id))
        .icon("truck"),
    )
    .await
}

/// The buying company's order approvers.
pub(crate) async fn approvers(
    facade: &Purchasing,
    tx: &MutationTransaction<'_>,
    portal: &PortalScope,
    company: i64,
) -> Result<Vec<i64>> {
    crate::approvals::approvers(
        &facade.authentication,
        tx,
        portal.scope(),
        company,
        APPROVE_ORDERS,
    )
    .await
}

/// Notifies each of `people` once, when Base can deliver to the account. The
/// write still commits when nobody can be told.
pub(crate) async fn tell(
    facade: &Purchasing,
    tx: &mut MutationTransaction<'_>,
    portal: &PortalScope,
    people: &mut Vec<i64>,
    notice: Notice,
) -> Result<()> {
    people.sort_unstable();
    people.dedup();
    people.truncate(MAX_RECIPIENTS);
    let recipients = facade.notifications.eligible(tx, people).await?;
    if !recipients.is_empty() {
        facade
            .notifications
            .notify(tx, portal.scope(), &recipients, &notice)
            .await?;
    }
    Ok(())
}
