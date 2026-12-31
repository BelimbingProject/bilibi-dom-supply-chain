//! The empty order picker on Receive goods gives a receiver a way out, and
//! only to a place the receiver may open. Proven as a member with no role, then
//! with a receipt-only role, then with list access.
use super::{order_line, supplier, Grants, COMPANY, OTHER_COMPANY};
use bilibi_authz::{
    grants::{Assignment, CreatedRole},
    roles::NewRole,
};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing::{
    self as buying, NewOpeningOrder, NewOrder, Order, Outcome, Purchasing,
};
use bilibi_supply_chain_receiving::{self as receiving, Receiving};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Kim, a contractor: a member with no desk and no role until this proof
/// gives one.
const MEMBER: i64 = 7;
const LIST: &str = "/supply-chain/purchase-orders";

/// The last page `Proof::page` rendered, shown when a check fails.
static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn check(holds: bool, what: &str) -> Result<()> {
    if holds {
        println!("receive picker OK: {what}");
        Ok(())
    } else {
        eprintln!("receive picker FAILED: {what}");
        if let Ok(html) = LAST.lock() {
            eprintln!("last page: {html}");
        }
        Err(Error::Internal)
    }
}

fn kept<T: std::fmt::Debug>(outcome: Outcome<T>, what: &str) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        other => {
            eprintln!("receive picker expected Saved for {what}, got {other:?}");
            Err(Error::Internal)
        }
    }
}

struct Proof<'a> {
    services: &'a Services,
    manager: &'a Scope,
    admin: &'a Scope,
    token: String,
}

impl Proof<'_> {
    async fn role(
        &self,
        db: &mut Db,
        company: i64,
        code: &str,
        capabilities: &[&str],
    ) -> Result<i64> {
        let grants = self.services.get::<Grants>("base/authz.grants")?;
        let capabilities: Vec<String> = capabilities.iter().map(|key| (*key).into()).collect();
        match grants
            .create_role_with_capabilities(
                db,
                self.admin,
                &NewRole {
                    company_id: Some(company),
                    name: code.into(),
                    code: code.into(),
                    description: "Receive picker proof".into(),
                },
                &capabilities,
            )
            .await?
        {
            CreatedRole::Created(role) => Ok(role),
            _ => Err(Error::Internal),
        }
    }
    /// Give or take `role` for the member in one company, as the ordinary
    /// company-bound grant does.
    async fn give(&self, db: &mut Db, role: i64, company: i64, on: bool) -> Result<()> {
        let grants = self.services.get::<Grants>("base/authz.grants")?;
        let mutations = self
            .services
            .get::<MutationBoundary>("base/database.mutations")?;
        let mut tx = mutations
            .begin(
                db.get_mut().await?,
                self.admin.mutation_context("receive_picker.assign"),
            )
            .await?;
        grants
            .assign_role_with_in(
                &mut tx,
                self.admin,
                MEMBER,
                role,
                on,
                &Assignment {
                    company_id: Some(company),
                    ..Default::default()
                },
            )
            .await?;
        tx.commit().await
    }
    async fn member(&self, db: &Db) -> Result<Scope> {
        self.services
            .get::<Authentication>("base/tenancy.authentication")?
            .authenticate(
                &**db.get().await?,
                self.admin.tenant(),
                MEMBER,
                "walkthrough".into(),
            )
            .await
    }
    /// The Receive goods page as `scope` sees it, after `events`.
    async fn page(
        &self,
        db: &mut Db,
        scope: &Scope,
        query: &[(&str, String)],
        events: &[Value],
    ) -> Result<LiveBody> {
        let pages = self
            .services
            .get::<PageService<Scope, Error>>("supply_chain/receiving.pages")?;
        let query: HashMap<String, String> = query
            .iter()
            .map(|(key, value)| ((*key).into(), value.clone()))
            .collect();
        let mut live = pages
            .0
            .mount(PageRequest {
                db,
                operation: "receive",
                scope: Some(scope),
                path: &HashMap::new(),
                query: &query,
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        let mut body = live
            .update(LiveRequest {
                db,
                scope,
                credential: &self.token,
                input: LiveInput::Refresh,
            })
            .await?;
        for event in events {
            body = live
                .update(LiveRequest {
                    db,
                    scope,
                    credential: &self.token,
                    input: LiveInput::Event(event),
                })
                .await?;
        }
        if let Ok(mut last) = LAST.lock() {
            last.clone_from(&body.html);
        }
        Ok(body)
    }
    async fn order_page(&self, db: &mut Db, scope: &Scope, id: i64) -> Result<String> {
        let pages = self
            .services
            .get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
        let html = pages
            .0
            .render(PageRequest {
                db,
                operation: "order",
                scope: Some(scope),
                path: &HashMap::from([("id".into(), id.to_string())]),
                query: &HashMap::new(),
                body: &[],
                framed: false,
            })
            .await?
            .html;
        if let Ok(mut last) = LAST.lock() {
            last.clone_from(&html);
        }
        Ok(html)
    }
    async fn sent(
        &self,
        db: &mut Db,
        company: i64,
        reference: &str,
        quantity: &str,
    ) -> Result<Order> {
        let p = self.services.get::<Purchasing>(buying::SERVICE)?;
        let supplier = p
            .list_suppliers(db, self.manager, company, true)
            .await?
            .first()
            .map(|s| s.id)
            .ok_or(Error::Internal)?;
        let draft = kept(
            p.create_order(
                db,
                self.manager,
                company,
                &NewOrder {
                    supplier_id: Some(supplier),
                    currency_code: "MYR".into(),
                    reference: reference.into(),
                    lines: vec![order_line("Dock item", quantity, "unit", "2", None)],
                    ..NewOrder::default()
                },
            )
            .await?,
            "draft order",
        )?;
        kept(
            p.submit_order(db, self.manager, company, draft.id).await?,
            "confirm order",
        )?;
        kept(
            p.send_order(db, self.manager, company, draft.id).await?,
            "send order",
        )
    }
}

async fn sign_in(db: &mut Db, services: &Services) -> Result<String> {
    Ok(services
        .get::<bilibi_user::UserService>("core/user.accounts")?
        .login(
            db,
            "contractor@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?
        .token)
}

/// The id a save redirected to (`/supply-chain/receipts/<id>`).
fn saved_id(body: &LiveBody, what: &str) -> Result<i64> {
    body.redirect
        .as_deref()
        .and_then(|path| path.rsplit('/').next())
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| {
            eprintln!("receive picker: {what} did not save: {}", body.html);
            Error::Internal
        })
}

fn today() -> String {
    jiff::Timestamp::now()
        .to_zoned(crate::zone())
        .date()
        .to_string()
}

fn post<T>(outcome: receiving::Outcome<T>, what: &str) -> Result<()> {
    match outcome {
        receiving::Outcome::Saved(_) => Ok(()),
        _ => {
            eprintln!("receive picker could not {what}");
            Err(Error::Internal)
        }
    }
}

fn empty(html: &str) -> bool {
    html.contains("order-picker-empty")
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    admin: &Scope,
    viewer: &Scope,
) -> Result<()> {
    let p = services.get::<Purchasing>(buying::SERVICE)?;
    let r = services.get::<Receiving>(receiving::SERVICE)?;
    let mut proof = Proof {
        services,
        manager,
        admin,
        token: sign_in(db, services).await?,
    };
    // A second company with a vendor of its own and nothing sent yet.
    if p.list_suppliers(db, manager, OTHER_COMPANY, true)
        .await?
        .is_empty()
    {
        kept(
            p.create_supplier(db, manager, OTHER_COMPANY, &supplier("DOCK-CO", "Dock Co."))
                .await?,
            "second company vendor",
        )?;
    }

    // A member with no role cannot receive: the page says so and offers no
    // list and no order.
    let denied = proof.page(db, viewer, &[], &[]).await?;
    check(
        denied.html.contains("receive-forbidden")
            && !denied.html.contains(LIST)
            && !empty(&denied.html),
        "a member without the receive right is refused and sent nowhere",
    )?;

    // Receipt-only access in the second company, which has nothing sent.
    let dock = proof
        .role(
            db,
            OTHER_COMPANY,
            "dock_receiver",
            &[
                receiving::VIEW,
                receiving::MANAGE_RECEIPTS,
                buying::RECEIVE_ORDERS,
            ],
        )
        .await?;
    proof.give(db, dock, OTHER_COMPANY, true).await?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    // The desk may already be there from an earlier proof.
    let _ = users.set_desk(db, admin, OTHER_COMPANY, MEMBER, true).await;
    let kim = proof.member(db).await?;
    let page = proof.page(db, &kim, &[], &[]).await?;
    check(
        empty(&page.html)
            && page.html.contains("No orders to receive")
            && page.html.contains("Ask Purchasing to check")
            && !page.html.contains(LIST)
            && !page.html.contains("View purchase orders")
            && !page.html.contains("Clear search"),
        "receipt-only access: no orders, a hint, no way to the order list",
    )?;

    // An opening order is history, never a choice.
    let steel = order_line("Finished steel", "10", "unit", "4.50", None);
    let supplier_id = p
        .list_suppliers(db, manager, OTHER_COMPANY, true)
        .await?
        .first()
        .map(|s| s.id)
        .ok_or(Error::Internal)?;
    let opening = kept(
        p.record_opening_order(
            db,
            manager,
            OTHER_COMPANY,
            &NewOpeningOrder {
                opening_reference: "PICKER-OLD-1".into(),
                supplier_id: Some(supplier_id),
                currency_code: "MYR".into(),
                reference: "Finished order".into(),
                expected_on: "2024-02-01".into(),
                lines: vec![steel],
                ..NewOpeningOrder::default()
            },
        )
        .await?,
        "opening order",
    )?;
    let page = proof.page(db, &kim, &[], &[]).await?;
    check(
        empty(&page.html) && !page.html.contains("PICKER-OLD-1"),
        "an opening order is not offered and the picker stays empty",
    )?;

    // List access in the same company adds the way out, to that company.
    let desk_role = proof
        .role(db, OTHER_COMPANY, "order_desk", &[buying::VIEW])
        .await?;
    proof.give(db, desk_role, OTHER_COMPANY, true).await?;
    let kim = proof.member(db).await?;
    let page = proof.page(db, &kim, &[], &[]).await?;
    let link = format!("{LIST}?company={OTHER_COMPANY}");
    check(
        page.html.contains("View purchase orders")
            && page.html.contains(&link)
            && !page.html.contains("Ask Purchasing to check"),
        "list access: the picker links to that company's purchase orders",
    )?;
    // Multi-company receiver: the order list link follows only the active
    // company, never another company where the reader holds Purchasing view.
    let here = proof
        .role(
            db,
            COMPANY,
            "dock_receiver_here",
            &[
                receiving::VIEW,
                receiving::MANAGE_RECEIPTS,
                buying::RECEIVE_ORDERS,
            ],
        )
        .await?;
    let here_list = proof
        .role(db, COMPANY, "order_desk_here", &[buying::VIEW])
        .await?;
    proof.give(db, here, COMPANY, true).await?;
    let _ = users.set_desk(db, admin, COMPANY, MEMBER, true).await;
    let both = proof.member(db).await?;
    let active = both
        .current_company()
        .map(|id| id.get())
        .ok_or(Error::Internal)?;
    check(
        active == COMPANY || active == OTHER_COMPANY,
        "multi-company receiver has one of the two desks active",
    )?;
    let (active_list, other_company) = if active == COMPANY {
        (here_list, OTHER_COMPANY)
    } else {
        proof.give(db, desk_role, OTHER_COMPANY, false).await?;
        proof.give(db, here_list, COMPANY, true).await?;
        (desk_role, COMPANY)
    };
    let active_no_list = proof.member(db).await?;
    let page = proof.page(db, &active_no_list, &[], &[]).await?;
    check(
        empty(&page.html)
            && page.html.contains("Ask Purchasing to check")
            && !page.html.contains("View purchase orders")
            && !page.html.contains(LIST),
        "multi-company receiver without Purchasing view in the active company gets the hint and no order list link",
    )?;
    let miss_no_list = proof
        .page(
            db,
            &active_no_list,
            &[],
            &[json!({"type": "filters", "filters[search]": "no-such-order"})],
        )
        .await?;
    check(
        miss_no_list.html.contains("Clear search")
            && !miss_no_list.html.contains("View purchase orders")
            && !miss_no_list.html.contains(LIST),
        "multi-company search miss without Purchasing view in the active company offers only Clear search",
    )?;
    proof.give(db, active_list, active, true).await?;
    let both_listed = proof.member(db).await?;
    let page = proof.page(db, &both_listed, &[], &[]).await?;
    let active_link = format!("{LIST}?company={active}");
    let other_link = format!("{LIST}?company={other_company}");
    check(
        page.html.contains("View purchase orders")
            && page.html.contains(&active_link)
            && !page.html.contains(&other_link)
            && !page.html.contains("Ask Purchasing to check"),
        "multi-company receiver with Purchasing view in both companies links only to the active company",
    )?;
    proof.give(db, here, COMPANY, false).await?;
    proof.give(db, here_list, COMPANY, false).await?;
    let _ = users.set_desk(db, admin, COMPANY, MEMBER, false).await;
    let kim = proof.member(db).await?;
    // Send a purchase order, return to the picker, receive part, find the rest.
    let order = proof.sent(db, OTHER_COMPANY, "PICKER-SENT", "10").await?;
    let page = proof.page(db, &kim, &[], &[]).await?;
    check(
        page.rows == 1
            && page
                .html
                .contains(&format!("Receive PO #{}", order.order_number))
            && page.html.contains(&format!(
                "href=\"/supply-chain/receive?order={}\"",
                order.id
            ))
            && page.html.contains("PICKER-SENT")
            && page.html.contains("Dock Co.")
            && !page.html.contains("receipt-editor"),
        "a sent order links directly to receiving, with its supplier and reference",
    )?;
    let list = proof
        .services
        .get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let landed = list
        .0
        .render(PageRequest {
            db,
            operation: "orders",
            scope: Some(&kim),
            path: &HashMap::new(),
            query: &HashMap::from([("company".into(), OTHER_COMPANY.to_string())]),
            body: &[],
            framed: false,
        })
        .await?;
    check(
        landed.html.contains("PICKER-SENT"),
        "the link lands on a list the reader may open, showing the order just sent",
    )?;
    let receive_href = format!("href=\"/supply-chain/receive?order={}\"", order.id);
    let note = "Receiving records the goods for this order.";
    let opening_html = proof.order_page(db, &kim, opening.order.id).await?;
    check(
        opening_html.contains("PICKER-OLD-1")
            && !opening_html.contains("order-receive-goods")
            && !opening_html.contains("/supply-chain/receive")
            && !opening_html.contains(note),
        "an opening order shows neither Receive goods nor the receiving note",
    )?;
    let with_both = proof.order_page(db, &kim, order.id).await?;
    check(
        with_both.contains("id=\"order-receive-goods\"")
            && with_both.contains(&receive_href)
            && with_both.contains("Receive goods")
            && !with_both.contains(note),
        "a sent order shows Receive goods when the reader holds receiving view and receipts manage in its company",
    )?;
    proof.give(db, dock, OTHER_COMPANY, false).await?;
    let reader = proof.member(db).await?;
    let without_receiving = proof.order_page(db, &reader, order.id).await?;
    check(
        !without_receiving.contains("order-receive-goods")
            && !without_receiving.contains("/supply-chain/receive")
            && without_receiving.contains("id=\"order-receiving-note\"")
            && without_receiving.contains(note),
        "a sent order hides Receive goods and shows the receiving note without receiving capabilities",
    )?;
    proof.give(db, here, COMPANY, true).await?;
    let _ = users.set_desk(db, admin, COMPANY, MEMBER, true).await;
    let reader = proof.member(db).await?;
    let other_company_only = proof.order_page(db, &reader, order.id).await?;
    check(
        !other_company_only.contains("order-receive-goods")
            && !other_company_only.contains("/supply-chain/receive")
            && other_company_only.contains(note),
        "receiving capabilities in another company do not show Receive goods for this order",
    )?;
    proof.give(db, here, COMPANY, false).await?;
    let _ = users.set_desk(db, admin, COMPANY, MEMBER, false).await;
    let view_only = proof
        .role(db, OTHER_COMPANY, "dock_view_only", &[receiving::VIEW])
        .await?;
    proof.give(db, view_only, OTHER_COMPANY, true).await?;
    let reader = proof.member(db).await?;
    let with_view_only = proof.order_page(db, &reader, order.id).await?;
    check(
        !with_view_only.contains("order-receive-goods")
            && !with_view_only.contains("/supply-chain/receive")
            && with_view_only.contains(note),
        "receiving view alone hides Receive goods and shows the receiving note",
    )?;
    proof.give(db, view_only, OTHER_COMPANY, false).await?;
    let manage_only = proof
        .role(
            db,
            OTHER_COMPANY,
            "dock_manage_only",
            &[receiving::MANAGE_RECEIPTS],
        )
        .await?;
    proof.give(db, manage_only, OTHER_COMPANY, true).await?;
    let reader = proof.member(db).await?;
    let with_manage_only = proof.order_page(db, &reader, order.id).await?;
    check(
        !with_manage_only.contains("order-receive-goods")
            && !with_manage_only.contains("/supply-chain/receive")
            && with_manage_only.contains(note),
        "receipts manage alone hides Receive goods and shows the receiving note",
    )?;
    proof.give(db, manage_only, OTHER_COMPANY, false).await?;
    proof.give(db, dock, OTHER_COMPANY, true).await?;
    // Losing a desk ends the member's sign-ins, so Kim signs in again before
    // saving a receipt.
    let sessions = services.get::<Sessions>("base/session.sessions")?;
    check(
        matches!(
            sessions.check(&**db.get().await?, &proof.token).await,
            Err(Error::Unauthorized)
        ),
        "removing the member's desk ended the sign-in they had",
    )?;
    proof.token = sign_in(db, services).await?;
    let kim = proof.member(db).await?;

    let miss = proof
        .page(
            db,
            &kim,
            &[],
            &[json!({"type": "filters", "filters[search]": "no-such-order"})],
        )
        .await?;
    check(
        miss.html
            .contains("No sent or partly received order matches this search.")
            && miss.html.contains("Clear search")
            && miss.html.contains("order-picker-clear")
            && miss.html.contains("View purchase orders"),
        "a search miss offers Clear search first, then the list",
    )?;
    let cleared = proof
        .page(
            db,
            &kim,
            &[],
            &[
                json!({"type": "filters", "filters[search]": "no-such-order"}),
                json!({"type": "clear_search"}),
            ],
        )
        .await?;
    check(
        !empty(&cleared.html) && !cleared.html.contains("Clear search"),
        "Clear search brings every order back",
    )?;
    let stale = proof
        .page(db, &kim, &[("order", "999999".into())], &[])
        .await?;
    check(
        stale.html.contains("order-unavailable") && !stale.html.contains("999999"),
        "a stale direct link says the order cannot be received against, nothing more",
    )?;

    let line = order.lines[0].id;
    let first = proof
        .page(
            db,
            &kim,
            &[("order", order.id.to_string())],
            &[json!({
                "type": "save_receipt",
                "receipt[received_on]": today(),
                format!("receipt[lines][{line}][received_quantity]"): "3",
            })],
        )
        .await?;
    let receipt_id = saved_id(&first, "first receipt")?;
    crate::draft_edit::prove(
        db,
        services,
        &kim,
        &proof.token,
        crate::draft_edit::Edit {
            service: "supply_chain/receiving.pages",
            operation: "receipt",
            id: receipt_id,
            original: "value=\"3\"",
            quantity: format!("receipt[lines][{line}][received_quantity]"),
            save: json!({
                "type":"update_receipt","receipt[received_on]":today(),
                "receipt[supplier_reference]":"Dock note",
                format!("receipt[lines][{line}][received_quantity]"):"4",
                format!("receipt[lines][{line}][rejected_quantity]"):"1",
                format!("receipt[lines][{line}][rejection_reason]"):"Broken seal",
            }),
        },
    )
    .await?;
    let edited = r
        .get_receipt(db, manager, OTHER_COMPANY, receipt_id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        edited.status == receiving::ReceiptStatus::Draft
            && edited.order_id == order.id
            && edited.supplier_reference.as_deref() == Some("Dock note")
            && edited.lines.len() == 1
            && edited.lines[0].received_quantity.normalize().to_string() == "4"
            && edited.lines[0].rejection_reason.as_deref() == Some("Broken seal"),
        "correct the draft in place and refuse a stale change",
    )?;
    post(
        r.post_receipt(db, manager, OTHER_COMPANY, receipt_id)
            .await?,
        "post first receipt",
    )?;
    let after = proof.page(db, &kim, &[], &[]).await?;
    check(
        after.html.contains(&format!("PO #{}", order.order_number))
            && after.html.contains("Partially received"),
        "after part is received the remainder is still offered",
    )?;
    let partial_with_both = proof.order_page(db, &kim, order.id).await?;
    check(
        partial_with_both.contains("id=\"order-receive-goods\"")
            && partial_with_both.contains(&receive_href)
            && !partial_with_both.contains(note),
        "a partially received order shows Receive goods when the reader holds receiving view and receipts manage",
    )?;
    proof.give(db, dock, OTHER_COMPANY, false).await?;
    let reader = proof.member(db).await?;
    let partial_without = proof.order_page(db, &reader, order.id).await?;
    check(
        !partial_without.contains("order-receive-goods")
            && !partial_without.contains("/supply-chain/receive")
            && partial_without.contains(note),
        "a partially received order hides Receive goods and shows the receiving note without receiving capabilities",
    )?;
    proof.give(db, dock, OTHER_COMPANY, true).await?;
    let kim = proof.member(db).await?;
    let balance = proof
        .page(db, &kim, &[("order", order.id.to_string())], &[])
        .await?;
    check(
        balance.html.contains("PICKER-SENT")
            && balance.html.contains("Company 002")
            && balance.html.contains(&format!(
                "id=\"receipt_lines_{line}_received_quantity\" value=\"6\""
            )),
        "a new delivery identifies the reference and buying company and starts with the outstanding balance",
    )?;
    let rest = proof
        .page(
            db,
            &kim,
            &[("order", order.id.to_string())],
            &[json!({
                "type": "save_receipt",
                "receipt[received_on]": today(),
                format!("receipt[lines][{line}][received_quantity]"): "6",
            })],
        )
        .await?;
    let rest_id = saved_id(&rest, "last receipt")?;
    post(
        r.post_receipt(db, manager, OTHER_COMPANY, rest_id).await?,
        "post last receipt",
    )?;
    let done = proof.page(db, &kim, &[], &[]).await?;
    check(
        empty(&done.html) && !done.html.contains(&format!("PO #{}", order.order_number)),
        "a fully received order leaves the picker and the way out returns",
    )?;
    let closed_html = proof.order_page(db, &kim, order.id).await?;
    check(
        closed_html.contains("order-final")
            && !closed_html.contains("order-receive-goods")
            && !closed_html.contains("/supply-chain/receive")
            && !closed_html.contains(note),
        "a closed order shows neither Receive goods nor the receiving note",
    )?;

    // More than 50 sent orders: a search still finds the oldest.
    let oldest = proof.sent(db, OTHER_COMPANY, "PICKER-OLDEST", "1").await?;
    for number in 0..52 {
        proof
            .sent(db, OTHER_COMPANY, &format!("PICKER-BULK-{number}"), "1")
            .await?;
    }
    let blank = proof.page(db, &kim, &[], &[]).await?;
    check(
        blank.rows == 25
            && blank
                .html
                .find("PICKER-BULK-51")
                .zip(blank.html.find("PICKER-BULK-50"))
                .is_some_and(|(newer, older)| newer < older)
            && !blank.html.contains("PICKER-OLDEST"),
        "the first page shows the newest sent orders first",
    )?;
    let last = proof
        .page(db, &kim, &[], &[json!({"type":"page", "page":"999"})])
        .await?;
    check(
        last.rows == 3
            && last.html.contains("PICKER-OLDEST")
            && last.query.get("page").is_some_and(|page| page == "3"),
        "a page past the end returns the last three orders",
    )?;
    let found = proof
        .page(
            db,
            &kim,
            &[],
            &[json!({"type": "filters", "filters[search]": "PICKER-OLDEST"})],
        )
        .await?;
    check(
        found.rows == 1
            && found.html.contains(&format!("PO #{}", oldest.order_number))
            && found
                .query
                .get("search")
                .is_some_and(|term| term == "PICKER-OLDEST"),
        "a search finds an order beyond the first 50",
    )?;

    let editor = proof
        .page(
            db,
            &kim,
            &[
                ("order", oldest.id.to_string()),
                ("search", "PICKER-OLDEST".into()),
            ],
            &[],
        )
        .await?;
    check(
        editor.html.contains("receipt-editor")
            && editor
                .html
                .contains("/supply-chain/receive?search=PICKER-OLDEST")
            && !editor.html.contains("order-filters"),
        "the form opens without a list above it and links back to the search",
    )?;

    // A second company: a member who may receive only in the first company
    // is not offered the second company's orders, and is not told they exist.
    proof.give(db, dock, OTHER_COMPANY, false).await?;
    proof.give(db, desk_role, OTHER_COMPANY, false).await?;
    proof.give(db, here, COMPANY, true).await?;
    let _ = users.set_desk(db, admin, COMPANY, MEMBER, true).await;
    let kim = proof.member(db).await?;
    let page = proof
        .page(db, &kim, &[("order", oldest.id.to_string())], &[])
        .await?;
    check(
        page.html.contains("order-unavailable")
            && !page.html.contains(&format!("PO #{}", oldest.order_number))
            && !page
                .html
                .contains(&format!("{LIST}?company={OTHER_COMPANY}")),
        "another company's order is neither offered nor linked",
    )?;
    // Leave Kim ready for a browser: receiving in the first company, where
    // nothing is sent. `RECEIVE_PICKER_LEAVE=list` adds the order list there;
    // `RECEIVE_PICKER_LEAVE=orders` leaves sent and partly received orders.
    match std::env::var("RECEIVE_PICKER_LEAVE").as_deref() {
        Ok("list") => proof.give(db, here_list, COMPANY, true).await?,
        Ok("orders") => {
            proof.give(db, dock, OTHER_COMPANY, true).await?;
            proof.token = sign_in(db, services).await?;
            proof
                .sent(db, OTHER_COMPANY, "East gate / van 18", "28")
                .await?;
            let split = proof
                .sent(db, OTHER_COMPANY, "Bay 6 • second delivery", "10")
                .await?;
            let kim = proof.member(db).await?;
            let draft = proof
                .page(
                    db,
                    &kim,
                    &[("order", split.id.to_string())],
                    &[json!({"type":"save_receipt","receipt[received_on]":today(),
                    format!("receipt[lines][{}][received_quantity]", split.lines[0].id):"3"})],
                )
                .await?;
            post(
                r.post_receipt(
                    db,
                    manager,
                    OTHER_COMPANY,
                    saved_id(&draft, "split delivery")?,
                )
                .await?,
                "split delivery",
            )?;
            proof
                .sent(
                    db,
                    OTHER_COMPANY,
                    "North depot – crates & pallets / 2345",
                    "12",
                )
                .await?;
        }
        _ => {}
    }
    Ok(())
}
