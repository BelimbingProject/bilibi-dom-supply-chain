//! A delivery notice from submission to receipt: the delivery order number is
//! asked for, the submission publishes one event and tells the receiving
//! team, a missing paper follows later, and receipts that name the notice
//! move it to received and back.
use super::{check, COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    DeliveryChanges, DeliveryDocumentKind, DeliveryStatus, NewDeliveryLine, NewDeliveryNotice,
    Outcome, Purchasing, Refusal,
};
use bilibi_supply_chain_receiving::{
    self as receiving, NewReceipt, NewReceiptLine, Outcome as ReceiptOutcome, Receiving, Reversal,
};
use bilibi_tenancy::{PortalScope, Scope};
use rust_decimal::Decimal;

const SUBMITTED: &str = "supply_chain/purchasing.delivery_notice_submitted";

async fn events(client: &tokio_postgres::Client, notice: i64) -> Result<Vec<serde_json::Value>> {
    Ok(client
        .query(
            "SELECT payload FROM base_events WHERE tenant_id=$1 AND name=$2 AND subject=$3",
            &[&TENANT, &SUBMITTED, &format!("delivery_notice:{notice}")],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    purchasing: &Purchasing,
    services: &Services,
    db: &mut Db,
    client: &tokio_postgres::Client,
    supplier: &PortalScope,
    staff: &Scope,
    order_id: i64,
    line_id: i64,
) -> Result<()> {
    println!("portal proof: a delivery notice from submission to receipt");
    let goods = services.get::<Receiving>(receiving::SERVICE)?;
    let Outcome::Saved(draft) = purchasing
        .portal_create_notice(
            db,
            supplier,
            &NewDeliveryNotice {
                order_id,
                notes: "Two pallets, rear gate".into(),
                lines: vec![NewDeliveryLine {
                    order_line_id: line_id,
                    quantity: "10".into(),
                }],
                ..NewDeliveryNotice::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let unnumbered = purchasing
        .portal_submit_notice(db, supplier, draft.id, &DeliveryChanges::default())
        .await?;
    check(
        matches!(
            &unnumbered,
            Outcome::Refused(Refusal::Invalid(errors))
                if errors.len() == 1 && errors[0].field == "delivery_order_number"
        ) && events(client, draft.id).await?.is_empty(),
        "a notice without a delivery order number is not submitted and publishes nothing",
    )?;
    let Outcome::Saved(notice) = purchasing
        .portal_submit_notice(
            db,
            supplier,
            draft.id,
            &DeliveryChanges {
                expected_version: Some(draft.version),
                reference: Some("DO-4471".into()),
                ..DeliveryChanges::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    check(
        notice.status == DeliveryStatus::Submitted
            && !notice.has_document(DeliveryDocumentKind::DeliveryNote),
        "a numbered notice is submitted while its delivery note is still missing",
    )?;
    let again = purchasing
        .portal_submit_notice(db, supplier, notice.id, &DeliveryChanges::default())
        .await?;
    let published = events(client, notice.id).await?;
    let path = bilibi_supply_chain_purchasing::delivery_notice_path(notice.id);
    check(
        matches!(again, Outcome::Refused(_))
            && published.len() == 1
            && published[0]["notice_id"] == notice.id
            && published[0]["delivery_order_number"] == "DO-4471"
            && published[0]["supplier_name"] == notice.supplier_name.as_str()
            && published[0]["url"] == path.as_str()
            && published[0]["line_count"] == 1
            && published[0]["lines"][0]["quantity"] == "10",
        "one submission publishes exactly one delivery_notice_submitted event",
    )?;
    let receivers: i64 = client
        .query_one(
            "SELECT count(*) FROM notifications n WHERE n.tenant_id=$1 AND n.url=$2 \
               AND EXISTS (SELECT 1 FROM users u WHERE u.tenant_id=n.tenant_id \
                             AND u.id=n.user_id AND u.kind='staff')",
            &[&TENANT, &path],
        )
        .await?
        .get(0);
    check(
        receivers > 0,
        "staff who receive goods are told, with a link to the notice's own address",
    )?;

    let receive = |quantity: &str| NewReceipt {
        order_id,
        delivery_notice_id: Some(notice.id),
        supplier_reference: "DO-4471".into(),
        lines: vec![NewReceiptLine {
            order_line_id: line_id,
            received_quantity: quantity.into(),
            ..NewReceiptLine::default()
        }],
        ..NewReceipt::default()
    };
    let ReceiptOutcome::Saved(first) = goods
        .create_receipt(db, staff, COMPANY, &receive("4"))
        .await?
    else {
        return Err(Error::Internal);
    };
    let ReceiptOutcome::Saved(first) = goods.post_receipt(db, staff, COMPANY, first.id).await?
    else {
        return Err(Error::Internal);
    };
    let partly = purchasing
        .delivery_notice_in_tenant(db, staff, notice.id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        first.delivery_notice_id == Some(notice.id)
            && partly.status == DeliveryStatus::Submitted
            && partly.lines[0].arrived == Decimal::from(4)
            && partly.lines[0].to_come() == Decimal::from(6),
        "a part receipt leaves the notice open with 4 of 10 arrived and 6 to come",
    )?;
    check(
        matches!(
            purchasing
                .decide_delivery_notice(db, staff, COMPANY, notice.id, false, Some("Too late"))
                .await?,
            Outcome::Refused(Refusal::NoticeGoodsReceived)
        ),
        "a notice with goods received against it is not rejected",
    )?;
    let late = purchasing
        .portal_upload_notice_document(
            db,
            supplier,
            notice.id,
            DeliveryDocumentKind::DeliveryNote,
            super::documents::pdf("late-delivery-note"),
        )
        .await?;
    let replaced = purchasing
        .portal_upload_notice_document(
            db,
            supplier,
            notice.id,
            DeliveryDocumentKind::DeliveryNote,
            super::documents::pdf("second-delivery-note"),
        )
        .await?;
    check(
        matches!(&late, Outcome::Saved(saved) if saved.has_document(DeliveryDocumentKind::DeliveryNote))
            && matches!(replaced, Outcome::Refused(_)),
        "the missing delivery note is added after submission, once",
    )?;

    let ReceiptOutcome::Saved(rest) = goods
        .create_receipt(db, staff, COMPANY, &receive("6"))
        .await?
    else {
        return Err(Error::Internal);
    };
    let ReceiptOutcome::Saved(rest) = goods.post_receipt(db, staff, COMPANY, rest.id).await? else {
        return Err(Error::Internal);
    };
    let closed = purchasing
        .delivery_notice_in_tenant(db, staff, notice.id)
        .await?
        .ok_or(Error::Internal)?;
    let after_close = purchasing
        .portal_upload_notice_document(
            db,
            supplier,
            notice.id,
            DeliveryDocumentKind::PackingList,
            super::documents::pdf("packing-list-after-receipt"),
        )
        .await?;
    check(
        closed.status == DeliveryStatus::Received
            && closed.lines[0].to_come().is_zero()
            && matches!(after_close, Outcome::Refused(_))
            && matches!(
                goods
                    .create_receipt(db, staff, COMPANY, &receive("1"))
                    .await?,
                ReceiptOutcome::Refused(_)
            ),
        "the receipt of the rest closes the notice: no more papers, no more receipts against it",
    )?;
    let ReceiptOutcome::Saved(_) = goods
        .reverse_receipt(
            db,
            staff,
            COMPANY,
            rest.id,
            &Reversal {
                reason: "Counted twice".into(),
                ..Reversal::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let reopened = purchasing
        .delivery_notice_in_tenant(db, staff, notice.id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        reopened.status == DeliveryStatus::Submitted
            && reopened.lines[0].arrived == Decimal::from(4)
            && events(client, notice.id).await?.len() == 1,
        "reversing that receipt reopens the notice at 4 of 10, and publishes no second submission",
    )?;
    Ok(())
}
