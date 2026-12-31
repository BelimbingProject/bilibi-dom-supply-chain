//! A delivery notice from submission to receipt: the delivery order number is
//! asked for, the submission publishes one event and tells the receiving
//! team, a missing paper follows later, and receipts that name the notice
//! move it to received and back.
use super::{check, COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    DeliveryChanges, DeliveryDocumentKind, DeliveryStatus, NewDeliveryLine, NewDeliveryNotice,
    NewGoodsReturn, NewOrder, NewOrderLine, OrderAmendment, Outcome, Purchasing, Refusal,
    ReturnLineInput, ReturnStatus, RECEIVE_ORDERS,
};
use bilibi_supply_chain_receiving::{
    self as receiving, NewReceipt, NewReceiptLine, Outcome as ReceiptOutcome, Receiving, Reversal,
};
use bilibi_tenancy::{Authentication, PortalScope, Scope};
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
    let receiver: i64 = client
        .query_one(
            "WITH identity AS (
               INSERT INTO user_identities(kind,email,password_hash,last_tenant_id)
               VALUES('staff','receiver-only@example.test','not-a-sign-in',$1) RETURNING id
             )
             INSERT INTO users(tenant_id,identity_id,kind,name)
             SELECT $1,id,'staff','Receiver only' FROM identity RETURNING id",
            &[&TENANT],
        )
        .await?
        .get(0);
    client
        .execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed)
             VALUES($1,$2,$3,true)",
            &[&TENANT, &receiver, &RECEIVE_ORDERS],
        )
        .await?;
    let goods = services.get::<Receiving>(receiving::SERVICE)?;
    let papers = Papers::new(
        purchasing, services, client, supplier, receiver, order_id, line_id,
    );
    let clerk = papers.clerk().await?;
    let elsewhere = papers.clerk_elsewhere().await?;
    let (rejected, cancelled, on_draft) = papers.closed_notices(db, staff, &clerk).await?;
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
    papers.attach(db, notice.id).await?;
    let awaited = papers.opens(db, &clerk, notice.id).await;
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
    let mut told = Vec::new();
    for user in [receiver, elsewhere.user()] {
        let count: i64 = client
            .query_one(
                "SELECT count(*) FROM notifications WHERE tenant_id=$1 AND url=$2 AND user_id=$3",
                &[&TENANT, &path, &user],
            )
            .await?
            .get(0);
        told.push(count);
    }
    check(
        told == [1, 0],
        "the receiving team of the buying company is told, with a link to the notice's own address",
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
        !on_draft
            && papers.opens(db, &clerk, notice.id).await
            && awaited
            && papers.opens(db, staff, rejected).await
            && !papers.opens(db, &clerk, rejected).await
            && papers.opens(db, staff, cancelled).await
            && !papers.opens(db, &clerk, cancelled).await
            && !papers.opens(db, &elsewhere, notice.id).await,
        "the receiving team opens a paper only while its notice awaits goods or is received, and only in its own company",
    )?;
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
    let supplier_id = purchasing
        .get_order(db, staff, COMPANY, order_id)
        .await?
        .ok_or(Error::Internal)?
        .supplier_id;
    short_orders(purchasing, &goods, db, supplier, staff, supplier_id).await
}

/// A notice whose order can take less than it announced: rejected before an
/// announced item arrives, amended, received or reversed without the notice,
/// filled elsewhere, or closed.
async fn short_orders(
    purchasing: &Purchasing,
    goods: &Receiving,
    db: &mut Db,
    supplier: &PortalScope,
    staff: &Scope,
    supplier_id: i64,
) -> Result<()> {
    let line = |description: &str, quantity: &str| NewOrderLine {
        description: description.into(),
        quantity: quantity.into(),
        unit: "piece".into(),
        unit_price: "1".into(),
        ..NewOrderLine::default()
    };
    let new = NewOrder {
        supplier_id: Some(supplier_id),
        currency_code: "MYR".into(),
        lines: vec![
            line("Announced goods", "10"),
            line("Unannounced goods", "5"),
            line("Spare goods", "5"),
        ],
        ..NewOrder::default()
    };
    let Outcome::Saved(order) = purchasing.create_order(db, staff, COMPANY, &new).await? else {
        return Err(Error::Internal);
    };
    let _ = purchasing
        .submit_order(db, staff, COMPANY, order.id)
        .await?;
    let Outcome::Saved(order) = purchasing.send_order(db, staff, COMPANY, order.id).await? else {
        return Err(Error::Internal);
    };
    let notice = |order_line_id: i64, quantity: &str| NewDeliveryNotice {
        order_id: order.id,
        reference: "DO-SHORT".into(),
        lines: vec![NewDeliveryLine {
            order_line_id,
            quantity: quantity.into(),
        }],
        ..NewDeliveryNotice::default()
    };
    let receipt =
        |order_line_id: i64, quantity: &str, delivery_notice_id: Option<i64>| NewReceipt {
            order_id: order.id,
            delivery_notice_id,
            lines: vec![NewReceiptLine {
                order_line_id,
                received_quantity: quantity.into(),
                ..NewReceiptLine::default()
            }],
            ..NewReceipt::default()
        };

    let rejected = submitted(purchasing, db, supplier, &notice(order.lines[0].id, "10")).await?;
    let amendment = OrderAmendment {
        reason: "Confirm delivery date".into(),
        expected_on: Some("2027-01-15".into()),
        lines: new.lines.clone(),
        ..OrderAmendment::default()
    };
    let Outcome::Saved(order_lines) = purchasing
        .amend_order(db, staff, COMPANY, order.id, &amendment)
        .await?
    else {
        return Err(Error::Internal);
    };
    let (first, second, third) = (
        order_lines.lines[0].id,
        order_lines.lines[1].id,
        order_lines.lines[2].id,
    );
    let other = posted(goods, db, staff, &receipt(second, "1", Some(rejected))).await?;
    let decided = purchasing
        .decide_delivery_notice(db, staff, COMPANY, rejected, false, Some("Wrong goods"))
        .await?;
    let reversed = goods
        .reverse_receipt(
            db,
            staff,
            COMPANY,
            other,
            &Reversal {
                reason: "Wrong goods".into(),
                ..Reversal::default()
            },
        )
        .await?;
    let turned_down = purchasing
        .delivery_notice_in_tenant(db, staff, rejected)
        .await?
        .ok_or(Error::Internal)?;
    check(
        matches!(decided, Outcome::Saved(_))
            && matches!(reversed, ReceiptOutcome::Saved(_))
            && turned_down.lines[0].to_come().is_zero(),
        "a rejected notice has nothing to come, and a receipt that moved nothing on it is reversed",
    )?;

    let amended = submitted(purchasing, db, supplier, &notice(first, "10")).await?;
    let Outcome::Saved(_) = purchasing
        .decide_delivery_notice(db, staff, COMPANY, amended, true, None)
        .await?
    else {
        return Err(Error::Internal);
    };
    let unnamed = posted(goods, db, staff, &receipt(first, "8", None)).await?;
    let capped = purchasing
        .delivery_notice_in_tenant(db, staff, amended)
        .await?
        .ok_or(Error::Internal)?;
    check(
        capped.status == DeliveryStatus::Accepted && capped.lines[0].to_come() == Decimal::from(2),
        "on an amended order, what is still to come is no more than the order line can take",
    )?;
    posted(goods, db, staff, &receipt(first, "2", Some(amended))).await?;
    let filled = purchasing
        .delivery_notice_in_tenant(db, staff, amended)
        .await?
        .ok_or(Error::Internal)?;
    check(
        filled.status == DeliveryStatus::Received
            && filled.lines[0].arrived == Decimal::from(2)
            && filled.lines[0].to_come().is_zero(),
        "the receipt that fills the order line closes the notice at 2 of 10",
    )?;

    let ReceiptOutcome::Saved(_) = goods
        .reverse_receipt(
            db,
            staff,
            COMPANY,
            unnamed,
            &Reversal {
                reason: "Posted by mistake".into(),
                ..Reversal::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let reopened = purchasing
        .delivery_notice_in_tenant(db, staff, amended)
        .await?
        .ok_or(Error::Internal)?;
    check(
        reopened.status == DeliveryStatus::Accepted
            && reopened.lines[0].to_come() == Decimal::from(8),
        "reversing a receipt that named no notice reopens the notice at 2 of 10",
    )?;
    posted(goods, db, staff, &receipt(first, "8", None)).await?;
    let refilled = purchasing
        .delivery_notice_in_tenant(db, staff, amended)
        .await?
        .ok_or(Error::Internal)?;
    check(
        refilled.status == DeliveryStatus::Received,
        "a receipt that names no notice closes it once its order line is filled",
    )?;
    let Outcome::Saved(back) = purchasing
        .create_return(
            db,
            staff,
            COMPANY,
            &NewGoodsReturn {
                order_id: Some(order.id),
                reason: "Damaged on arrival".into(),
                lines: vec![ReturnLineInput {
                    order_line_id: first,
                    quantity: "5".into(),
                }],
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let Outcome::Saved(back) = purchasing
        .submit_return(db, staff, COMPANY, back.id)
        .await?
    else {
        return Err(Error::Internal);
    };

    let elsewhere = submitted(purchasing, db, supplier, &notice(second, "5")).await?;
    posted(goods, db, staff, &receipt(second, "5", None)).await?;
    posted(goods, db, staff, &receipt(third, "1", Some(elsewhere))).await?;
    let empty = purchasing
        .delivery_notice_in_tenant(db, staff, elsewhere)
        .await?
        .ok_or(Error::Internal)?;
    check(
        empty.status == DeliveryStatus::Submitted && empty.lines[0].to_come().is_zero(),
        "a notice with nothing arrived is not received, even with its line filled",
    )?;
    let closed_short = purchasing
        .delivery_notice_in_tenant(db, staff, amended)
        .await?
        .ok_or(Error::Internal)?;
    check(
        back.status == ReturnStatus::Posted && closed_short.status == DeliveryStatus::Received,
        "a later receipt does not reopen a received notice, though a return made room",
    )?;

    let open = submitted(purchasing, db, supplier, &notice(third, "4")).await?;
    let Outcome::Saved(_) = purchasing
        .close_order(db, staff, COMPANY, order.id, "Close remaining balance")
        .await?
    else {
        return Err(Error::Internal);
    };
    let closed = purchasing
        .delivery_notice_in_tenant(db, staff, open)
        .await?
        .ok_or(Error::Internal)?;
    check(
        closed.status == DeliveryStatus::Submitted && closed.lines[0].to_come().is_zero(),
        "a notice on a closed order shows nothing more to come",
    )?;
    Ok(())
}

async fn submitted(
    purchasing: &Purchasing,
    db: &mut Db,
    supplier: &PortalScope,
    new: &NewDeliveryNotice,
) -> Result<i64> {
    let Outcome::Saved(draft) = purchasing.portal_create_notice(db, supplier, new).await? else {
        return Err(Error::Internal);
    };
    let Outcome::Saved(notice) = purchasing
        .portal_submit_notice(
            db,
            supplier,
            draft.id,
            &DeliveryChanges {
                expected_version: Some(draft.version),
                ..DeliveryChanges::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    Ok(notice.id)
}

async fn posted(goods: &Receiving, db: &mut Db, staff: &Scope, new: &NewReceipt) -> Result<i64> {
    let ReceiptOutcome::Saved(draft) = goods.create_receipt(db, staff, COMPANY, new).await? else {
        return Err(Error::Internal);
    };
    let ReceiptOutcome::Saved(receipt) = goods.post_receipt(db, staff, COMPANY, draft.id).await?
    else {
        return Err(Error::Internal);
    };
    Ok(receipt.id)
}

/// Who may open a notice's papers. The receive capability alone opens them
/// only while the notice awaits goods or is received, in its own company.
struct Papers<'a> {
    purchasing: &'a Purchasing,
    services: &'a Services,
    client: &'a tokio_postgres::Client,
    supplier: &'a PortalScope,
    receiver: i64,
    order_id: i64,
    line_id: i64,
}

impl<'a> Papers<'a> {
    fn new(
        purchasing: &'a Purchasing,
        services: &'a Services,
        client: &'a tokio_postgres::Client,
        supplier: &'a PortalScope,
        receiver: i64,
        order_id: i64,
        line_id: i64,
    ) -> Self {
        Self {
            purchasing,
            services,
            client,
            supplier,
            receiver,
            order_id,
            line_id,
        }
    }

    async fn seal(&self, user: i64, company: i64) -> Result<Scope> {
        self.client
            .execute(
                "INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES($1,$2,$3)",
                &[&TENANT, &user, &company],
            )
            .await?;
        self.services
            .get::<Authentication>("base/tenancy.authentication")?
            .authenticate(self.client, TENANT, user, "walkthrough".into())
            .await
    }

    /// The receive-only account, working in the buying company.
    async fn clerk(&self) -> Result<Scope> {
        self.seal(self.receiver, COMPANY).await
    }

    /// A second receive-only account whose only desk is another company.
    async fn clerk_elsewhere(&self) -> Result<Scope> {
        let other: i64 = self
            .client
            .query_one(
                "SELECT min(company_id) FROM user_desks WHERE tenant_id=$1 AND company_id<>$2",
                &[&TENANT, &COMPANY],
            )
            .await?
            .try_get(0)?;
        let user: i64 = self
            .client
            .query_one(
                "WITH identity AS (
                   INSERT INTO user_identities(kind,email,password_hash,last_tenant_id)
                   VALUES('staff','receiver-elsewhere@example.test','not-a-sign-in',$1) RETURNING id
                 )
                 INSERT INTO users(tenant_id,identity_id,kind,name)
                 SELECT $1,id,'staff','Receiver elsewhere' FROM identity RETURNING id",
                &[&TENANT],
            )
            .await?
            .get(0);
        self.client
            .execute(
                "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed)
                 VALUES($1,$2,$3,true)",
                &[&TENANT, &user, &RECEIVE_ORDERS],
            )
            .await?;
        self.seal(user, other).await
    }

    async fn draft(&self, db: &mut Db) -> Result<i64> {
        let Outcome::Saved(draft) = self
            .purchasing
            .portal_create_notice(
                db,
                self.supplier,
                &NewDeliveryNotice {
                    order_id: self.order_id,
                    reference: "DO-4470".into(),
                    lines: vec![NewDeliveryLine {
                        order_line_id: self.line_id,
                        quantity: "1".into(),
                    }],
                    ..NewDeliveryNotice::default()
                },
            )
            .await?
        else {
            return Err(Error::Internal);
        };
        self.attach(db, draft.id).await?;
        Ok(draft.id)
    }

    async fn attach(&self, db: &mut Db, notice: i64) -> Result<()> {
        match self
            .purchasing
            .portal_upload_notice_document(
                db,
                self.supplier,
                notice,
                DeliveryDocumentKind::ShippingDocument,
                super::documents::pdf("shipping-document"),
            )
            .await?
        {
            Outcome::Saved(_) => Ok(()),
            _ => Err(Error::Internal),
        }
    }

    /// One rejected and one cancelled notice, each holding a paper, and
    /// whether `clerk` opened the second one's paper while it was a draft.
    async fn closed_notices(
        &self,
        db: &mut Db,
        staff: &Scope,
        clerk: &Scope,
    ) -> Result<(i64, i64, bool)> {
        let rejected = self.draft(db).await?;
        let Outcome::Saved(_) = self
            .purchasing
            .portal_submit_notice(db, self.supplier, rejected, &DeliveryChanges::default())
            .await?
        else {
            return Err(Error::Internal);
        };
        let Outcome::Saved(_) = self
            .purchasing
            .decide_delivery_notice(db, staff, COMPANY, rejected, false, Some("Wrong order"))
            .await?
        else {
            return Err(Error::Internal);
        };
        let cancelled = self.draft(db).await?;
        let on_draft = self.opens(db, clerk, cancelled).await;
        let Outcome::Saved(_) = self
            .purchasing
            .portal_cancel_notice(db, self.supplier, cancelled)
            .await?
        else {
            return Err(Error::Internal);
        };
        Ok((rejected, cancelled, on_draft))
    }

    async fn opens(&self, db: &mut Db, reader: &Scope, notice: i64) -> bool {
        self.purchasing
            .open_notice_document(
                db,
                reader,
                COMPANY,
                notice,
                DeliveryDocumentKind::ShippingDocument,
            )
            .await
            .is_ok()
    }
}
