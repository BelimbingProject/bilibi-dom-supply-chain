//! The portal isolation proof: two supplier customer accounts, each affiliated
//! with its own supplier company, see and change only their own purchase
//! orders, delivery notices and delivery documents.
//!
//! It runs through the same `Purchasing` facade the web portal calls, with the
//! sealed `PortalScope` a portal session gets, so it proves the owner's checks
//! rather than the page's. The same proof runs in the composed walkthrough and
//! when only this Domain's modules are mounted (it uses Purchasing and Core
//! services, nothing from another Domain).
mod documents;
mod notice_flow;

use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    DeliveryChanges, DeliveryStatus, FreightChanges, FreightStatus, NewDeliveryLine,
    NewDeliveryNotice, NewForwarder, NewFreightBill, NewOpeningOrder, NewOrder, NewOrderLine,
    OrderAmendment, Outcome, Purchasing, Refusal, SERVICE,
};
use bilibi_tenancy::{Authentication, PortalScope, Scope};

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const PERSON_A: i64 = 101;
const PERSON_B: i64 = 102;
const USER_A: i64 = 101;
const USER_B: i64 = 102;
const IDENTITY_A: i64 = 101;
const IDENTITY_B: i64 = 102;
const AFFILIATION_A: i64 = 101;
const AFFILIATION_B: i64 = 102;
const PERSON_F: i64 = 201;
const USER_F: i64 = 201;
const IDENTITY_F: i64 = 201;
const AFFILIATION_F: i64 = 201;

fn check(condition: bool, step: &str) -> Result<()> {
    if condition {
        println!("{step}: PASS");
        Ok(())
    } else {
        println!("{step}: FAIL");
        Err(Error::Internal)
    }
}

/// Creates a customer of `organisation`: a Person, an affiliation there, a
/// customer account and identity. No password is usable; the proof signs in
/// through the sealed authentication, never a browser.
async fn customer(
    client: &tokio_postgres::Client,
    person: i64,
    user: i64,
    identity: i64,
    affiliation: i64,
    organisation: i64,
    name: &str,
    email: &str,
) -> Result<()> {
    client
        .execute(
            "INSERT INTO persons(id,tenant_id,name,kind,code) VALUES($1,$2,$3,'human',$4) ON CONFLICT DO NOTHING",
            &[&person, &TENANT, &name, &format!("PORTAL-{person}")],
        )
        .await?;
    client
        .execute(
            "INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            &[&affiliation, &TENANT, &person, &organisation],
        )
        .await?;
    client
        .execute(
            "INSERT INTO user_identities(id,kind,tenant_id,email,password_hash,last_tenant_id) OVERRIDING SYSTEM VALUE \
             VALUES($1,'customer',$2,$3,'not-a-sign-in',$2) ON CONFLICT DO NOTHING",
            &[&identity, &TENANT, &email],
        )
        .await?;
    client
        .execute(
            "INSERT INTO users(id,tenant_id,identity_id,kind,name,person_id,affiliation_id,organisation_id) \
             VALUES($1,$2,$3,'customer',$4,$5,$6,$7) ON CONFLICT DO NOTHING",
            &[&user, &TENANT, &identity, &name, &person, &affiliation, &organisation],
        )
        .await?;
    Ok(())
}

async fn seal(
    client: &tokio_postgres::Client,
    authentication: &Authentication,
    user: i64,
) -> Result<PortalScope> {
    let scope: Scope = authentication
        .authenticate(client, TENANT, user, "walkthrough".into())
        .await?;
    PortalScope::seal(scope)
}

/// Gives the customer its portal role through Authz's portal-role seam.
async fn grant(
    db: &mut Db,
    mutations: &MutationBoundary,
    grants: &Grants,
    portal: &PortalScope,
    role: &str,
) -> Result<()> {
    let client = db.get_mut().await?;
    let mut tx = mutations
        .begin(client, portal.mutation_context("walkthrough.portal_role"))
        .await?;
    grants.assign_portal_role_in(&mut tx, portal, role).await?;
    tx.commit().await
}

pub async fn run(
    db: &mut Db,
    client: &tokio_postgres::Client,
    services: &Services,
    admin: &Scope,
    manager: &Scope,
) -> Result<()> {
    println!("portal proof: composed platform; the proof itself uses only Purchasing and Core");
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;

    let supplier_row = |code: &str| {
        let code = code.to_owned();
        async move {
            client
                .query_one(
                    "SELECT s.id,s.party_id FROM supply_chain_purchasing_suppliers s \
                     WHERE s.tenant_id=$1 AND s.company_id=$2 AND s.code=$3",
                    &[&TENANT, &COMPANY, &code],
                )
                .await
                .map(|row| (row.get::<_, i64>(0), row.get::<_, Option<i64>>(1)))
        }
    };
    let (supplier_a, organisation_a) = supplier_row("KEDAI-BESI").await?;
    let (_, organisation_b) = supplier_row("PACK-CO").await?;
    let organisation_a = organisation_a.ok_or(Error::Internal)?;
    let organisation_b = organisation_b.ok_or(Error::Internal)?;

    println!("portal proof: creating supplier A customer");
    customer(
        client,
        PERSON_A,
        USER_A,
        IDENTITY_A,
        AFFILIATION_A,
        organisation_a,
        "Supplier A customer",
        "supplier-a@example.test",
    )
    .await?;
    println!("portal proof: creating supplier B customer");
    customer(
        client,
        PERSON_B,
        USER_B,
        IDENTITY_B,
        AFFILIATION_B,
        organisation_b,
        "Supplier B customer",
        "supplier-b@example.test",
    )
    .await?;
    println!("portal proof: sealing supplier A");
    let portal_a = seal(client, &authentication, USER_A).await?;
    println!("portal proof: sealing supplier B");
    let portal_b = seal(client, &authentication, USER_B).await?;
    println!("portal proof: granting roles");
    grant(db, &mutations, &grants, &portal_a, "portal_customer").await?;
    grant(db, &mutations, &grants, &portal_a, "supplier_portal").await?;
    grant(db, &mutations, &grants, &portal_b, "portal_customer").await?;
    grant(db, &mutations, &grants, &portal_b, "supplier_portal").await?;

    let new = NewOrder {
        supplier_id: Some(supplier_a),
        currency_code: "MYR".into(),
        lines: vec![NewOrderLine {
            description: "Portal proof goods".into(),
            quantity: "100".into(),
            unit: "piece".into(),
            unit_price: "5".into(),
            ..NewOrderLine::default()
        }],
        ..NewOrder::default()
    };
    let Outcome::Saved(order) = purchasing.create_order(db, admin, COMPANY, &new).await? else {
        return Err(Error::Internal);
    };
    let _ = purchasing
        .submit_order(db, admin, COMPANY, order.id)
        .await?;
    let Outcome::Saved(order) = purchasing.send_order(db, admin, COMPANY, order.id).await? else {
        return Err(Error::Internal);
    };
    let line = order.lines.first().ok_or(Error::Internal)?.clone();

    println!("portal proof: reading orders as each supplier");
    let orders_a = purchasing.portal_supplier_orders(db, &portal_a).await?;
    let orders_b = purchasing.portal_supplier_orders(db, &portal_b).await?;
    check(
        orders_a.iter().any(|own| own.id == order.id),
        "supplier A sees its own order",
    )?;
    check(
        !orders_b.iter().any(|other| other.id == order.id),
        "supplier B cannot see supplier A's order",
    )?;
    check(
        purchasing
            .portal_supplier_order(db, &portal_b, order.id)
            .await?
            .is_none(),
        "supplier B cannot open supplier A's order",
    )?;
    println!("portal proof: an opening order is not the supplier's");
    let opening = NewOpeningOrder {
        opening_reference: "PORTAL-OLD-1".into(),
        supplier_id: Some(supplier_a),
        currency_code: "MYR".into(),
        lines: vec![NewOrderLine {
            description: "Portal proof finished goods".into(),
            quantity: "3".into(),
            unit: "piece".into(),
            unit_price: "2".into(),
            ..NewOrderLine::default()
        }],
        ..NewOpeningOrder::default()
    };
    let opening = match purchasing
        .record_opening_order(db, admin, COMPANY, &opening)
        .await?
    {
        Outcome::Saved(opening) => opening.order,
        _ => return Err(Error::Internal),
    };
    let listed = purchasing.portal_supplier_orders(db, &portal_a).await?;
    let opened = purchasing
        .portal_supplier_order(db, &portal_a, opening.id)
        .await?;
    let notice = purchasing
        .portal_create_notice(
            db,
            &portal_a,
            &NewDeliveryNotice {
                order_id: opening.id,
                lines: vec![NewDeliveryLine {
                    order_line_id: opening.lines[0].id,
                    quantity: "1".into(),
                }],
                ..NewDeliveryNotice::default()
            },
        )
        .await;
    check(
        listed.iter().all(|own| own.id != opening.id)
            && opened.is_none()
            && matches!(notice, Err(Error::NotFound)),
        "supplier A neither sees an opening order nor sends goods against it",
    )?;
    println!("portal proof: a non-open order is not the supplier's");
    let draft = match purchasing
        .create_order(
            db,
            admin,
            COMPANY,
            &NewOrder {
                supplier_id: Some(supplier_a),
                currency_code: "MYR".into(),
                lines: vec![NewOrderLine {
                    description: "Portal proof draft".into(),
                    quantity: "1".into(),
                    unit: "piece".into(),
                    unit_price: "1".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?
    {
        Outcome::Saved(draft) => draft,
        _ => return Err(Error::Internal),
    };
    check(
        purchasing
            .portal_supplier_order(db, &portal_a, draft.id)
            .await?
            .is_none(),
        "supplier A cannot open its own non-open order",
    )?;
    let draft_line = draft.lines.first().ok_or(Error::Internal)?.id;
    check(
        matches!(
            purchasing
                .portal_create_notice(
                    db,
                    &portal_a,
                    &NewDeliveryNotice {
                        order_id: draft.id,
                        lines: vec![NewDeliveryLine {
                            order_line_id: draft_line,
                            quantity: "1".into(),
                        }],
                        ..NewDeliveryNotice::default()
                    },
                )
                .await,
            Err(Error::NotFound)
        ),
        "supplier A cannot notice a non-open order",
    )?;

    println!("portal proof: creating a notice as supplier A");
    let input = NewDeliveryNotice {
        order_id: order.id,
        reference: "PROOF-A".into(),
        lines: vec![NewDeliveryLine {
            order_line_id: line.id,
            quantity: "30".into(),
        }],
        ..NewDeliveryNotice::default()
    };
    let notice = match purchasing
        .portal_create_notice(db, &portal_a, &input)
        .await?
    {
        Outcome::Saved(notice) => notice,
        refusal => {
            println!("supplier A could not create a notice: {refusal:?}");
            return Err(Error::Internal);
        }
    };
    check(
        purchasing
            .portal_supplier_notice(db, &portal_b, notice.id)
            .await?
            .is_none(),
        "supplier B cannot read supplier A's delivery notice",
    )?;
    let changes = DeliveryChanges {
        notes: Some("changed by B".into()),
        ..DeliveryChanges::default()
    };
    check(
        matches!(
            purchasing
                .portal_update_notice(db, &portal_b, notice.id, &changes)
                .await,
            Err(Error::NotFound)
        ),
        "supplier B cannot change supplier A's delivery notice",
    )?;
    check(
        matches!(
            purchasing
                .portal_submit_notice(db, &portal_b, notice.id, &DeliveryChanges::default())
                .await,
            Err(Error::NotFound)
        ),
        "supplier B cannot submit supplier A's delivery notice",
    )?;
    // The over-ship cap: a quantity above the open line quantity is refused.
    let oversized = NewDeliveryNotice {
        order_id: order.id,
        lines: vec![NewDeliveryLine {
            order_line_id: line.id,
            quantity: "999999".into(),
        }],
        ..NewDeliveryNotice::default()
    };
    check(
        matches!(
            purchasing
                .portal_create_notice(db, &portal_a, &oversized)
                .await?,
            Outcome::Refused(_)
        ),
        "a notice above the open quantity is refused",
    )?;
    let mut competing = input.clone();
    competing.lines[0].quantity = "51".into();
    let Outcome::Saved(other) = purchasing
        .portal_create_notice(db, &portal_a, &competing)
        .await?
    else {
        return Err(Error::Internal);
    };
    documents::run(
        &purchasing,
        db,
        client,
        &portal_a,
        &portal_b,
        manager,
        &notice,
    )
    .await?;

    let original_line = line.id;
    let amendment = OrderAmendment {
        reason: "Confirm delivery date".into(),
        expected_on: Some("2027-01-15".into()),
        lines: new.lines.clone(),
        ..OrderAmendment::default()
    };
    let Outcome::Saved(amended) = purchasing
        .amend_order(db, admin, COMPANY, order.id, &amendment)
        .await?
    else {
        return Err(Error::Internal);
    };
    let line = amended.lines.first().ok_or(Error::Internal)?;
    let mut reduction = amendment.clone();
    reduction.lines[0].quantity = "29".into();
    check(
        matches!(
            purchasing.amend_order(db, admin, COMPANY, order.id, &reduction).await?,
            Outcome::Refused(Refusal::Invalid(errors))
                if errors.iter().any(|error| error.line == Some(1) && error.message.contains("30"))
        ),
        "an amendment cannot reduce the line below the 30 units already claimed",
    )?;
    let mut replacement = amendment;
    replacement.lines[0].unit = "box".into();
    check(
        line.id != original_line
            && matches!(
                purchasing
                    .amend_order(db, admin, COMPANY, order.id, &replacement)
                    .await?,
                Outcome::Refused(Refusal::Invalid(_))
            ),
        "delivery claims follow a new line version and keep its item and unit in place",
    )?;
    competing.lines[0].order_line_id = line.id;
    let Outcome::Saved(_) = purchasing
        .record_receipt(
            db,
            admin,
            COMPANY,
            order.id,
            &[bilibi_supply_chain_purchasing::ReceiptLine {
                line_id: line.id,
                quantity: 20.into(),
            }],
            rust_decimal::Decimal::ZERO,
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let detail = purchasing
        .portal_supplier_order(db, &portal_a, order.id)
        .await?
        .ok_or(Error::Internal)?;
    let draft = purchasing
        .portal_supplier_notice(db, &portal_a, other.id)
        .await?
        .ok_or(Error::Internal)?;
    let submitted = purchasing
        .portal_supplier_notice(db, &portal_a, notice.id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        detail.balances[&line.id].available == 50.into()
            && detail.balances[&line.id].announced == 30.into()
            && draft.lines[0].order_line_id == line.id
            && draft.lines[0].open == 50.into()
            && submitted.lines[0].order_line_id == original_line
            && submitted.lines[0].open == 80.into(),
        "100 ordered, 20 received, 30 submitted leaves 50 and excludes each notice's own claim",
    )?;
    check(
        matches!(
            purchasing
                .portal_create_notice(db, &portal_a, &competing)
                .await?,
            Outcome::Refused(_)
        ) && matches!(
            purchasing
                .portal_update_notice(
                    db,
                    &portal_a,
                    other.id,
                    &DeliveryChanges {
                        lines: Some(competing.lines.clone()),
                        ..DeliveryChanges::default()
                    }
                )
                .await?,
            Outcome::Refused(_)
        ) && matches!(
            purchasing
                .portal_submit_notice(db, &portal_a, other.id, &DeliveryChanges::default())
                .await?,
            Outcome::Refused(_)
        ),
        "creation, editing and a competing draft's submission all refuse 51",
    )?;
    let update = DeliveryChanges {
        expected_version: Some(other.version),
        lines: Some(vec![NewDeliveryLine {
            order_line_id: original_line,
            quantity: "49".into(),
        }]),
        ..DeliveryChanges::default()
    };
    check(
        matches!(
            purchasing
                .portal_submit_notice(
                    db,
                    &portal_a,
                    other.id,
                    &DeliveryChanges {
                        expected_version: None,
                        ..update.clone()
                    }
                )
                .await?,
            Outcome::Refused(Refusal::StaleDraft)
        ),
        "notice submission with edits requires a draft version",
    )?;
    check(
        matches!(
            purchasing.portal_update_notice(db, &portal_a, other.id, &update).await?,
            Outcome::Saved(saved) if saved.lines[0].quantity == 49.into()
                && saved.lines[0].order_line_id == line.id
        ) && matches!(
            purchasing
                .portal_submit_notice(db, &portal_a, other.id, &update)
                .await?,
            Outcome::Refused(Refusal::StaleDraft)
        ),
        "an older line ID preserves the edit, and a stale draft version cannot submit it",
    )?;
    check(
        matches!(
            purchasing
                .portal_cancel_notice(db, &portal_a, other.id)
                .await?,
            Outcome::Saved(_)
        ) && purchasing
            .portal_supplier_order(db, &portal_a, order.id)
            .await?
            .is_some_and(|detail| detail.balances[&line.id].available == 50.into()),
        "cancelled notices do not claim any quantity",
    )?;

    println!("portal proof: forwarder and freight bill lifecycle");
    let approvers = crate::order_approvers::OrderApprovers::add(client).await?;
    let forwarder = match purchasing
        .create_forwarder(
            db,
            admin,
            COMPANY,
            &NewForwarder {
                code: "PROOF-FWD".into(),
                name: "Proof Forwarder".into(),
                ..NewForwarder::default()
            },
        )
        .await?
    {
        Outcome::Saved(forwarder) => forwarder,
        refusal => {
            println!("staff could not create a forwarder: {refusal:?}");
            return Err(Error::Internal);
        }
    };
    let forwarder_organisation = forwarder.party_id.ok_or(Error::Internal)?;
    customer(
        client,
        PERSON_F,
        USER_F,
        IDENTITY_F,
        AFFILIATION_F,
        forwarder_organisation,
        "Forwarder customer",
        "forwarder@example.test",
    )
    .await?;
    let portal_f = seal(client, &authentication, USER_F).await?;
    grant(db, &mutations, &grants, &portal_f, "portal_customer").await?;
    grant(db, &mutations, &grants, &portal_f, "forwarder_portal").await?;
    check(
        matches!(
            purchasing
                .assign_forwarder(db, admin, COMPANY, notice.id, forwarder.id)
                .await?,
            Outcome::Saved(_)
        ),
        "staff assign the forwarder to the submitted notice",
    )?;
    let assigned = purchasing
        .portal_forwarder_notices(db, &portal_f, 10)
        .await?;
    check(
        assigned.iter().any(|assigned| {
            assigned.id == notice.id
                && !assigned.lines.is_empty()
                && assigned.lines.iter().all(|line| {
                    line.quantity > rust_decimal::Decimal::ZERO
                        && line.ordered.is_zero()
                        && line.received.is_zero()
                        && line.noticed_elsewhere.is_zero()
                        && line.open.is_zero()
                })
        }),
        "the forwarder sees its assigned notice",
    )?;
    let bill = match purchasing
        .portal_create_freight_bill(
            db,
            &portal_f,
            &NewFreightBill {
                notice_id: notice.id,
                currency_code: "MYR".into(),
                amount: "100.00".into(),
                reference: "FWD-BILL-1".into(),
                ..NewFreightBill::default()
            },
        )
        .await?
    {
        Outcome::Saved(bill) => bill,
        refusal => {
            println!("the forwarder could not create a bill: {refusal:?}");
            return Err(Error::Internal);
        }
    };
    check(
        bill.status == FreightStatus::Draft,
        "the forwarder drafts a bill for its assigned notice",
    )?;
    let edited = match purchasing
        .portal_update_freight_bill(
            db,
            &portal_f,
            bill.id,
            &FreightChanges {
                amount: Some("125.00".into()),
                reference: Some("FWD-BILL-1-EDITED".into()),
                ..FreightChanges::default()
            },
        )
        .await?
    {
        Outcome::Saved(bill) => bill,
        refusal => {
            println!("the forwarder could not edit its bill: {refusal:?}");
            return Err(Error::Internal);
        }
    };
    check(
        matches!(
            purchasing
                .portal_submit_freight_bill(
                    db,
                    &portal_f,
                    bill.id,
                    &FreightChanges {
                        amount: Some("75.25".into()),
                        ..FreightChanges::default()
                    }
                )
                .await?,
            Outcome::Refused(Refusal::StaleDraft)
        ),
        "freight submission with edits requires a draft version",
    )?;
    check(
        matches!(
            purchasing
                .portal_submit_freight_bill(
                    db,
                    &portal_f,
                    bill.id,
                    &FreightChanges {
                        expected_version: Some(bill.version),
                        amount: Some("120.00".into()),
                        ..FreightChanges::default()
                    },
                )
                .await?,
            Outcome::Refused(Refusal::StaleDraft)
        ) && purchasing
            .portal_forwarder_bills(db, &portal_f, 10)
            .await?
            .iter()
            .any(|saved| {
                saved.id == bill.id
                    && saved.status == FreightStatus::Draft
                    && saved.amount == 125.into()
            }),
        "a stale freight form preserves the newer saved amount and draft status",
    )?;
    check(
        edited.amount
            == "125.00"
                .parse::<rust_decimal::Decimal>()
                .unwrap_or_default()
            && edited.reference.as_deref() == Some("FWD-BILL-1-EDITED"),
        "the forwarder edits its own undecided bill",
    )?;
    check(
        matches!(
            purchasing
                .portal_submit_freight_bill(db, &portal_f, bill.id, &FreightChanges { expected_version: Some(edited.version), notes: Some("Sent with bill".into()), ..FreightChanges::default() })
                .await?,
            Outcome::Saved(bill) if bill.notes.as_deref() == Some("Sent with bill")
        ),
        "the forwarder submits its bill",
    )?;
    check(
        approvers.only_here(client, "Freight bill ").await?,
        "a submitted freight bill goes to order approvers of the buying company",
    )?;
    check(
        matches!(
            purchasing
                .decide_freight_bill(db, admin, COMPANY, bill.id, false, None)
                .await?,
            Outcome::Refused(_)
        ),
        "staff cannot reject a bill without a reason",
    )?;
    check(
        matches!(
            purchasing
                .decide_freight_bill(
                    db,
                    admin,
                    COMPANY,
                    bill.id,
                    false,
                    Some("Amount does not match the notice.")
                )
                .await?,
            Outcome::Saved(_)
        ),
        "staff reject a submitted bill with a reason",
    )?;
    check(
        matches!(
            purchasing
                .portal_update_freight_bill(
                    db,
                    &portal_f,
                    bill.id,
                    &FreightChanges {
                        notes: Some("edited after the decision".into()),
                        ..FreightChanges::default()
                    }
                )
                .await?,
            Outcome::Refused(_)
        ),
        "the forwarder cannot edit a decided bill",
    )?;
    let second = match purchasing
        .portal_create_freight_bill(
            db,
            &portal_f,
            &NewFreightBill {
                notice_id: notice.id,
                currency_code: "MYR".into(),
                amount: "90.00".into(),
                reference: "FWD-BILL-2".into(),
                ..NewFreightBill::default()
            },
        )
        .await?
    {
        Outcome::Saved(bill) => bill,
        refusal => {
            println!("the forwarder could not create a second bill: {refusal:?}");
            return Err(Error::Internal);
        }
    };
    check(
        matches!(
            purchasing
                .portal_submit_freight_bill(db, &portal_f, second.id, &FreightChanges::default())
                .await?,
            Outcome::Saved(_)
        ),
        "the forwarder submits its second bill",
    )?;
    client
        .execute(
            "UPDATE users SET deleted_at=now() WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &USER_F],
        )
        .await?;
    let accepted_bill = purchasing
        .decide_freight_bill(db, admin, COMPANY, second.id, true, None)
        .await;
    client
        .execute(
            "UPDATE users SET deleted_at=NULL WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &USER_F],
        )
        .await?;
    check(
        matches!(accepted_bill?, Outcome::Saved(_))
            && client
                .query_opt(
                    "SELECT id FROM notifications WHERE tenant_id=$1 AND title=$2 LIMIT 1",
                    &[
                        &TENANT,
                        &format!("Freight bill {} was accepted.", second.bill_number),
                    ],
                )
                .await?
                .is_none(),
        "staff accept a submitted bill when the creator account is inactive",
    )?;
    let bills = purchasing.portal_forwarder_bills(db, &portal_f, 10).await?;
    check(
        bills
            .iter()
            .any(|saved| saved.id == bill.id && saved.status == FreightStatus::Rejected)
            && bills
                .iter()
                .any(|saved| saved.id == second.id && saved.status == FreightStatus::Accepted),
        "the forwarder sees its own decided bills",
    )?;
    let Outcome::Saved(extra) = purchasing
        .portal_create_notice(
            db,
            &portal_a,
            &NewDeliveryNotice {
                order_id: order.id,
                reference: "PROOF-INACTIVE-CREATOR".into(),
                lines: vec![NewDeliveryLine {
                    order_line_id: line.id,
                    quantity: "1".into(),
                }],
                ..NewDeliveryNotice::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let Outcome::Saved(extra) = purchasing
        .portal_submit_notice(
            db,
            &portal_a,
            extra.id,
            &DeliveryChanges {
                expected_version: Some(extra.version),
                lines: Some(vec![NewDeliveryLine {
                    order_line_id: line.id,
                    quantity: "2".into(),
                }]),
                ..DeliveryChanges::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    client
        .execute(
            "UPDATE users SET deleted_at=now() WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &USER_A],
        )
        .await?;
    let decided_notice = purchasing
        .decide_delivery_notice(db, admin, COMPANY, extra.id, true, None)
        .await;
    client
        .execute(
            "UPDATE users SET deleted_at=NULL WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &USER_A],
        )
        .await?;
    check(
        matches!(decided_notice?, Outcome::Saved(_))
            && client
                .query_opt(
                    "SELECT id FROM notifications WHERE tenant_id=$1 AND title=$2 LIMIT 1",
                    &[
                        &TENANT,
                        &format!("Delivery notice {} was accepted.", extra.notice_number),
                    ],
                )
                .await?
                .is_none(),
        "staff accept a delivery notice when the creator account is inactive",
    )?;

    check(
        extra.lines[0].quantity == 2.into()
            && purchasing
                .portal_supplier_order(db, &portal_a, order.id)
                .await?
                .is_some_and(|detail| detail.balances[&line.id].available == 48.into()),
        "the accepted notice claims the two units submitted, not the one originally saved",
    )?;
    let Outcome::Saved(_) = purchasing
        .assign_forwarder(db, admin, COMPANY, extra.id, forwarder.id)
        .await?
    else {
        return Err(Error::Internal);
    };
    let assigned = purchasing
        .portal_forwarder_notices(db, &portal_f, 10)
        .await?;
    check(
        assigned.len() == 2 && assigned[1].id == notice.id,
        "the lower-numbered shipment is the second choice",
    )?;
    let input = NewFreightBill {
        notice_id: assigned[1].id,
        amount: "75.25".into(),
        currency_code: "EUR".into(),
        reference: "Freight 3".into(),
        notes: "Second shipment".into(),
    };
    let Outcome::Saved(bill) = purchasing
        .portal_create_freight_bill(db, &portal_f, &input)
        .await?
    else {
        return Err(Error::Internal);
    };
    check(
        purchasing
            .portal_forwarder_bills(db, &portal_f, 10)
            .await?
            .iter()
            .any(|saved| {
                saved.id == bill.id
                    && saved.notice_id == notice.id
                    && saved.currency_code == "EUR"
                    && saved.amount == rust_decimal::Decimal::new(7525, 2)
                    && saved.reference.as_deref() == Some("Freight 3")
                    && saved.notes.as_deref() == Some("Second shipment")
            }),
        "a draft for the second shipment retains all five entries",
    )?;

    notice_flow::run(
        &purchasing,
        services,
        db,
        client,
        &portal_a,
        admin,
        order.id,
        line.id,
    )
    .await?;
    check(
        approvers.only_here(client, "Delivery notice ").await?,
        "a submitted delivery notice goes to order approvers of the buying company",
    )?;

    let Outcome::Saved(draft) = purchasing
        .portal_create_notice(
            db,
            &portal_a,
            &NewDeliveryNotice {
                order_id: order.id,
                lines: vec![NewDeliveryLine {
                    order_line_id: line.id,
                    quantity: "1".into(),
                }],
                ..NewDeliveryNotice::default()
            },
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let Outcome::Saved(_) = purchasing
        .close_order(db, admin, COMPANY, order.id, "Close remaining balance")
        .await?
    else {
        return Err(Error::Internal);
    };
    for lines in [
        None,
        Some(vec![NewDeliveryLine {
            order_line_id: line.id,
            quantity: "2".into(),
        }]),
    ] {
        check(
            matches!(
                purchasing
                    .portal_submit_notice(
                        db,
                        &portal_a,
                        draft.id,
                        &DeliveryChanges {
                            expected_version: Some(draft.version),
                            lines,
                            ..DeliveryChanges::default()
                        },
                    )
                    .await?,
                Outcome::Refused(Refusal::OrderNotFound)
            ),
            "a closed order refuses notice submission",
        )?;
    }
    let saved = purchasing
        .portal_supplier_notice(db, &portal_a, draft.id)
        .await?
        .ok_or(Error::Internal)?;
    check(
        saved.status == DeliveryStatus::Draft && saved.lines[0].quantity == 1.into(),
        "a refused submission preserves the saved draft",
    )?;

    println!("portal proof: isolated mode is the same run with only this Domain mounted");
    Ok(())
}
