//! A fresh installation. Use the contributed roles as reconciled and the
//! ordinary company-bound grant path, without substituting direct allows.
use crate::{
    line, order_line, order_review, request_review, staff_admin, supplier, warehouse, Grants,
    WalkthroughContext, COMPANY, MANAGER, OTHER_COMPANY, TENANT, VIEWER,
};
use bilibi_authz::grants::Assignment;
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_supply_chain_purchasing as buy;
use bilibi_supply_chain_receiving as goods;
use bilibi_supply_chain_warehouse as stock;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;
use std::collections::HashMap;

const REQUESTER: i64 = 3;
const BUYER: i64 = 7;

pub(super) async fn job(
    db: &mut Db,
    ctx: &WalkthroughContext,
    user: i64,
    code: &str,
    assign: bool,
) -> Result<()> {
    let role = bilibi_authz::roles::coded_roles(&**db.get().await?, &ctx.admin)
        .await?
        .into_iter()
        .find(|r| r.code == code)
        .ok_or(Error::NotFound)?;
    let grants = ctx.services.get::<Grants>("base/authz.grants")?;
    let company_id = (!matches!(
        code,
        "staff" | "tenant_owner" | "clerk" | "manager" | "viewer" | "supply_chain"
    ))
    .then_some(COMPANY);
    let mutations = ctx
        .services
        .get::<MutationBoundary>("base/database.mutations")?;
    let mut tx = mutations
        .begin(
            db.get_mut().await?,
            ctx.admin.mutation_context("job_roles.assign"),
        )
        .await?;
    grants
        .assign_role_with_in(
            &mut tx,
            &ctx.admin,
            user,
            role.id,
            assign,
            &Assignment {
                company_id,
                ..Default::default()
            },
        )
        .await?;
    tx.commit().await?;
    Ok(())
}

fn saved<T>(outcome: buy::Outcome<T>) -> T {
    match outcome {
        buy::Outcome::Saved(record) => record,
        buy::Outcome::Refused(why) => panic!("{}", why.text()),
        buy::Outcome::CompanyArchived => panic!("unexpected archived company"),
    }
}

fn forbidden<T>(result: Result<T>, risk: &str) {
    assert!(matches!(result, Err(Error::Forbidden)), "{risk}");
}

pub(super) async fn actor(db: &Db, ctx: &WalkthroughContext, user: i64) -> Result<Scope> {
    ctx.services
        .get::<Authentication>("base/tenancy.authentication")?
        .authenticate(&**db.get().await?, TENANT, user, "walkthrough".into())
        .await
}

/// A Tenant Admin renames the holders of ordinary Supply Chain jobs and is
/// refused for a holder of the approver job, which stays with the Owner.
async fn account_help(db: &mut Db, ctx: &WalkthroughContext) -> Result<()> {
    use bilibi_user::{AccountError, AccountField};
    const HELPER: i64 = MANAGER;
    const TARGET: i64 = BUYER;
    let role = bilibi_authz::roles::coded_roles(&**db.get().await?, &ctx.admin)
        .await?
        .into_iter()
        .find(|r| r.code == "tenant_admin")
        .ok_or(Error::NotFound)?;
    let grants = ctx.services.get::<Grants>("base/authz.grants")?;
    job(db, ctx, HELPER, "warehouse", false).await?;
    grants
        .assign_role(db, &ctx.admin, HELPER, role.id, true)
        .await?;
    let helper = actor(db, ctx, HELPER).await?;
    let helper_caps =
        bilibi_authz::effective_grants_in_company(&**db.get().await?, &helper, Some(COMPANY))
            .await?
            .allowed;
    assert!(
        helper_caps
            .iter()
            .copied()
            .filter(|k| k.starts_with("supply-chain."))
            .all(|k| k == buy::MANAGE_APPROVAL_RULES),
        "helper must hold no Supply Chain job capabilities"
    );
    job(db, ctx, TARGET, bilibi_company::SUPPLY_CHAIN_ROLE, false).await?;
    let plain = actor(db, ctx, TARGET).await?;
    assert!(
        !bilibi_authz::effective_grants_in_company(&**db.get().await?, &plain, Some(COMPANY))
            .await?
            .allowed
            .iter()
            .any(|k| k.starts_with("supply-chain.")),
        "target must start without Supply Chain capabilities"
    );
    let users = ctx
        .services
        .get::<bilibi_user::UserService>("core/user.accounts")?;
    for (code, label) in [
        ("purchase_requester", "Purchase requester"),
        ("purchasing_buyer", "Buyer"),
        (bilibi_company::SUPPLY_CHAIN_ROLE, "Supply chain"),
        ("warehouse", "Warehouse"),
    ] {
        job(db, ctx, TARGET, code, true).await?;
        let held = actor(db, ctx, TARGET).await?;
        assert!(
            bilibi_authz::effective_grants_in_company(&**db.get().await?, &held, Some(COMPANY))
                .await?
                .allowed
                .iter()
                .any(|k| k.starts_with("supply-chain.")),
            "{label} must grant Supply Chain capabilities"
        );
        let account = users.account(db, &helper, TARGET).await?;
        let name = format!("{label} holder");
        let renamed = users
            .update_account(
                db,
                &helper,
                TARGET,
                account.version,
                AccountField::Name,
                &name,
            )
            .await
            .unwrap_or_else(|_| panic!("a Tenant Admin must be able to rename a {label} holder"));
        assert_eq!(renamed.name, name);
        job(db, ctx, TARGET, code, false).await?;
    }
    let account = users.account(db, &helper, VIEWER).await?;
    assert!(
        matches!(
            users
                .update_account(
                    db,
                    &helper,
                    VIEWER,
                    account.version,
                    AccountField::Name,
                    "Renamed"
                )
                .await,
            Err(AccountError::Outranked)
        ),
        "an approver account stays with the Owner"
    );
    job(db, ctx, TARGET, bilibi_company::SUPPLY_CHAIN_ROLE, true).await?;
    grants
        .assign_role(db, &ctx.admin, HELPER, role.id, false)
        .await?;
    job(db, ctx, HELPER, "warehouse", true).await?;
    println!("A Tenant Admin maintains ordinary job holders but not the approver");
    Ok(())
}

pub(super) async fn run(ctx: &WalkthroughContext, db: &mut Db) -> Result<()> {
    let services = &ctx.services;
    let admin = &ctx.admin;
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let p = services.get::<buy::Purchasing>(buy::SERVICE)?;
    let r = services.get::<goods::Receiving>(goods::SERVICE)?;
    let w = services.get::<stock::Warehouse>(stock::SERVICE)?;
    for (user, old) in [
        (MANAGER, "manager"),
        (BUYER, "clerk"),
        (VIEWER, "viewer"),
        (REQUESTER, "clerk"),
    ] {
        job(db, ctx, user, old, false).await?;
        job(db, ctx, user, "staff", true).await?;
    }
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let mut deliveries = pages
        .0
        .mount(PageRequest {
            db,
            operation: "deliveries",
            scope: Some(&ctx.manager),
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let open_forwarder = serde_json::json!({"type": "open_forwarder"});
    let opened = deliveries
        .update(LiveRequest {
            db,
            scope: &ctx.manager,
            credential: "walkthrough",
            input: LiveInput::Event(&open_forwarder),
        })
        .await?;
    assert!(opened.html.contains("forwarder-editor"));
    job(db, ctx, MANAGER, "tenant_owner", false).await?;
    let demoted = actor(db, ctx, MANAGER).await?;
    let refreshed = deliveries
        .update(LiveRequest {
            db,
            scope: &demoted,
            credential: "walkthrough",
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(!refreshed.html.contains("forwarder-editor"));
    let unlinked = actor(db, ctx, REQUESTER).await?;
    staff_admin(db, services, &unlinked, "Requester").await?;
    let staff = actor(db, ctx, REQUESTER).await?;
    let input = buy::NewRequest {
        title: "  Spare fittings  ".into(),
        currency_code: "USD".into(),
        lines: vec![line("Fitting,  8 mm", "2.5", "kg")],
        ..Default::default()
    };
    let keys = bilibi_authz::effective_capabilities(&**db.get().await?, &staff).await?;
    assert!(!keys.iter().any(|k| k.starts_with("supply-chain.")));
    forbidden(
        p.create_request(db, &staff, COMPANY, &input).await,
        "unassigned demand",
    );
    forbidden(
        p.list_suppliers(db, &staff, COMPANY, true).await,
        "supplier contacts",
    );
    forbidden(
        r.list_receipts(db, &staff, COMPANY, Default::default())
            .await,
        "delivery activity",
    );
    forbidden(
        w.list_transfer_orders(db, &staff, COMPANY, Default::default())
            .await,
        "stock movements",
    );
    println!("Staff has a desk and no Supply Chain access");

    job(db, ctx, VIEWER, "purchasing_approver", true).await?;
    let no_desk = actor(db, ctx, VIEWER).await?;
    forbidden(
        p.list_orders(db, &no_desk, COMPANY, Default::default())
            .await,
        "deskless order access",
    );
    staff_admin(db, services, &no_desk, "Reviewer").await?;
    let reviewer = actor(db, ctx, VIEWER).await?;
    job(db, ctx, REQUESTER, "purchase_requester", true).await?;
    let requester = actor(db, ctx, REQUESTER).await?;
    let mine = saved(p.create_request(db, &requester, COMPANY, &input).await?);
    let another = saved(p.create_request(db, admin, COMPANY, &input).await?);
    let page = p
        .browse_requests(
            db,
            &requester,
            &[COMPANY],
            None,
            &buy::ListBrowse {
                search: "Fitting".into(),
                sort: "number".into(),
                descending: true,
                offset: 0,
                limit: 1,
            },
        )
        .await?;
    assert_eq!((page.total, page.rows[0].id), (1, mine.id));
    assert_eq!(
        p.list_requests(db, &requester, COMPANY, Default::default())
            .await?
            .len(),
        1
    );
    request_reads(db, &registry, &p, &requester, &input, mine.id, another.id).await?;
    assert!(p
        .get_request_in_tenant(db, &requester, another.id)
        .await?
        .is_none());
    assert!(
        matches!(
            p.cancel_request(db, &requester, COMPANY, another.id, "Duplicate")
                .await?,
            buy::Outcome::Refused(buy::Refusal::RequestNotFound)
        ),
        "another person's request must survive"
    );
    forbidden(
        p.list_orders(db, &requester, COMPANY, Default::default())
            .await,
        "purchase prices",
    );
    forbidden(
        p.submit_request(db, &requester, COMPANY, mine.id).await,
        "self-confirmation without a rule",
    );
    request_review::publish_rule(db, services, admin, COMPANY).await?;
    let pending = saved(p.submit_request(db, &requester, COMPANY, mine.id).await?);
    assert_eq!(pending.status, buy::RequestStatus::Submitted);
    let approved =
        request_review::decide(db, services, &reviewer, COMPANY, mine.id, true, "").await?;
    assert_eq!(approved.status, buy::RequestStatus::Approved);
    forbidden(
        p.create_request(db, &reviewer, COMPANY, &input).await,
        "reviewer preparing requests",
    );
    println!("Requester sees only personal requests. A separate approver decided the request");

    job(db, ctx, BUYER, "purchasing_buyer", true).await?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    users.set_desk(db, admin, COMPANY, BUYER, true).await?;
    let buyer = actor(db, ctx, BUYER).await?;
    forbidden(
        p.list_orders(db, &buyer, OTHER_COMPANY, Default::default())
            .await,
        "second desk widening buyer authority",
    );
    // The Buyer job holds no vendor rights in the shared company records, so
    // adding or linking a new supplier company names the role that does.
    let vendors_only = p
        .create_supplier(db, &buyer, COMPANY, &supplier("PARTS", "Parts supplier"))
        .await?;
    match vendors_only {
        buy::Outcome::Refused(why @ buy::Refusal::NeedsSupplyChain(_)) => {
            assert!(why.text().contains("Supply chain role"), "{}", why.text());
            assert_eq!(
                why.text().matches("administrator").count(),
                1,
                "{}",
                why.text()
            );
        }
        _ => panic!("a Buyer must be told to ask for the Supply chain role"),
    }
    let legacy = saved(
        p.create_supplier(db, admin, COMPANY, &supplier("LEGACY", "Legacy supplier"))
            .await?,
    );
    let legacy_party = legacy.party_id.expect("legacy vendor party");
    db.get()
        .await?
        .execute(
            "UPDATE supply_chain_purchasing_suppliers SET party_kind=NULL,party_id=NULL WHERE id=$1",
            &[&legacy.id],
        )
        .await?;
    let link_new = p
        .create_supplier_for_party(
            db,
            &buyer,
            COMPANY,
            legacy_party,
            &supplier("LINKED", "Linked supplier"),
        )
        .await?;
    match link_new {
        buy::Outcome::Refused(why @ buy::Refusal::NeedsSupplyChain(_)) => {
            assert!(why.text().contains("Supply chain role"), "{}", why.text());
        }
        _ => panic!(
            "a Buyer linking a new supplier to a Core company must be told to ask for the Supply chain role"
        ),
    }
    let mut suppliers_page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "suppliers",
            scope: Some(&buyer),
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    suppliers_page
        .update(LiveRequest {
            db,
            scope: &buyer,
            credential: "walkthrough",
            input: LiveInput::Refresh,
        })
        .await?;
    let open_add = serde_json::json!({"type": "open_supplier"});
    let refused_add = suppliers_page
        .update(LiveRequest {
            db,
            scope: &buyer,
            credential: "walkthrough",
            input: LiveInput::Event(&open_add),
        })
        .await?;
    assert!(!refused_add.html.contains("supplier-editor"));
    assert!(refused_add.html.contains("Supply chain role"));
    let open_link = serde_json::json!({"type": "open_link", "id": legacy.id.to_string()});
    let opened_link = suppliers_page
        .update(LiveRequest {
            db,
            scope: &buyer,
            credential: "walkthrough",
            input: LiveInput::Event(&open_link),
        })
        .await?;
    assert!(opened_link.html.contains("supplier-link-editor"));
    let linked = saved(
        p.update_supplier(
            db,
            &buyer,
            COMPANY,
            legacy.id,
            &buy::SupplierChanges {
                party: Some(("company".into(), legacy_party)),
                ..Default::default()
            },
        )
        .await?,
    );
    assert_eq!(linked.party_id, Some(legacy_party));
    job(db, ctx, BUYER, "supply_chain", true).await?;
    job(db, ctx, BUYER, "purchasing_buyer", false).await?;
    let buyer = actor(db, ctx, BUYER).await?;
    let vendor = saved(
        p.create_supplier(db, &buyer, COMPANY, &supplier("PARTS", "Parts supplier"))
            .await?,
    );
    let vendor = saved(
        p.update_supplier(
            db,
            &buyer,
            COMPANY,
            vendor.id,
            &buy::SupplierChanges {
                contact_name: Some("Sales office".into()),
                ..Default::default()
            },
        )
        .await?,
    );
    assert_eq!(vendor.contact_name.as_deref(), Some("Sales office"));
    forbidden(
        p.create_tax_code(db, &buyer, COMPANY, &crate::tax_code("X", "Tax", "5"))
            .await,
        "buyer changing tax rates",
    );
    let draft = buy::OrderFromRequest {
        supplier_id: Some(vendor.id),
        currency_code: "USD".into(),
        lines: Some(vec![order_line("Fitting", "2.5", "kg", "19.73", None)]),
        ..Default::default()
    };
    forbidden(
        p.create_order_from_request(db, &reviewer, COMPANY, mine.id, &draft)
            .await,
        "reviewer placing orders",
    );
    let order = saved(
        p.create_order_from_request(db, &buyer, COMPANY, mine.id, &draft)
            .await?,
    );
    forbidden(
        p.submit_order(db, &buyer, COMPANY, order.id).await,
        "buyer confirming spend without a rule",
    );
    ask_to_confirm(db, ctx, &order).await?;
    order_review::publish_rule(db, services, admin, COMPANY).await?;
    saved(p.submit_order(db, &buyer, COMPANY, order.id).await?);
    order_review::vote(db, services, &reviewer, COMPANY, order.id, true, "").await?;
    forbidden(
        p.cancel_order(db, &buyer, COMPANY, order.id, "Duplicate")
            .await,
        "buyer undoing a reviewed order",
    );
    let cancelled = saved(
        p.cancel_order(db, &reviewer, COMPANY, order.id, "Duplicate")
            .await?,
    );
    assert_eq!(cancelled.status, buy::OrderStatus::Cancelled);
    let next = saved(
        p.create_order_from_request(db, &buyer, COMPANY, mine.id, &draft)
            .await?,
    );
    saved(p.submit_order(db, &buyer, COMPANY, next.id).await?);
    order_review::vote(db, services, &reviewer, COMPANY, next.id, true, "").await?;
    let sent = saved(p.send_order(db, &buyer, COMPANY, next.id).await?);
    let receive_href = format!("href=\"/supply-chain/receive?order={}\"", sent.id);
    let receiving_note = "Receiving records the goods for this order.";
    for (label, reader) in [("buyer", &buyer), ("approver", &reviewer)] {
        let html = order_html(db, &pages, reader, sent.id).await?;
        assert!(
            !html.contains("order-receive-goods")
                && !html.contains("/supply-chain/receive")
                && html.contains(receiving_note),
            "{label} must see the receiving note without Receive goods on a sent order"
        );
    }
    let receiver_html = order_html(db, &pages, admin, sent.id).await?;
    assert!(
        receiver_html.contains("id=\"order-receive-goods\"")
            && receiver_html.contains(&receive_href)
            && !receiver_html.contains(receiving_note),
        "a holder of receiving view and receipts manage must see Receive goods on a sent order"
    );
    let delivery = goods::NewReceipt {
        order_id: sent.id,
        lines: vec![goods::NewReceiptLine {
            order_line_id: sent.lines[0].id,
            received_quantity: "1".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    forbidden(
        r.create_receipt(db, &buyer, COMPANY, &delivery).await,
        "buyer certifying delivery",
    );
    println!(
        "Supply chain added the supplier and ordered. Only the reviewer cancelled reviewed spend"
    );

    job(db, ctx, MANAGER, "warehouse", true).await?;
    let worker = actor(db, ctx, MANAGER).await?;
    forbidden(
        p.get_order(db, &worker, COMPANY, next.id).await,
        "warehouse reading full purchase prices",
    );
    forbidden(
        r.configure(db, &worker, COMPANY, "50").await,
        "warehouse loosening tolerance",
    );
    forbidden(
        r.list_landed_costs(db, &worker, COMPANY, Default::default())
            .await,
        "warehouse accessing valuations",
    );
    assert_eq!(
        p.receivable_orders(
            db,
            &worker,
            &[COMPANY],
            &buy::ListBrowse {
                search: String::new(),
                sort: "number".into(),
                descending: true,
                offset: 0,
                limit: 10,
            }
        )
        .await?
        .rows[0]
            .id,
        sent.id
    );
    let goods::Outcome::Saved(receipt) = r.create_receipt(db, &worker, COMPANY, &delivery).await?
    else {
        panic!("receipt draft")
    };
    let detail = registry
        .read(
            db,
            &worker,
            "supply_chain.receiving.receipt.get",
            &serde_json::json!({"company_id":COMPANY, "receipt_id":receipt.id}),
        )
        .await
        .expect("read draft");
    let record = &detail["result"]["record"];
    assert!(record["posting_revision"].is_string());
    let physical = &record["lines"][0];
    assert_eq!(physical["order_line_id"], sent.lines[0].id);
    assert!(
        physical.get("unit_price").is_none(),
        "warehouse operation exposed acquisition prices"
    );
    let goods::Outcome::Saved(posted) = r.post_receipt(db, &worker, COMPANY, receipt.id).await?
    else {
        panic!("receipt posting")
    };
    assert_eq!(posted.status, goods::ReceiptStatus::Posted);
    let order = p
        .get_order(db, &reviewer, COMPANY, sent.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(order.lines[0].received_quantity, crate::decimal("1"));
    let buyer_partial = order_html(db, &pages, &buyer, sent.id).await?;
    assert!(
        !buyer_partial.contains("order-receive-goods")
            && !buyer_partial.contains("/supply-chain/receive")
            && buyer_partial.contains(receiving_note),
        "buyer must see the receiving note without Receive goods on a partially received order"
    );
    let receiver_partial = order_html(db, &pages, admin, sent.id).await?;
    assert!(
        receiver_partial.contains("id=\"order-receive-goods\"")
            && receiver_partial.contains(&receive_href)
            && !receiver_partial.contains(receiving_note),
        "a holder of receiving view and receipts manage must see Receive goods on a partially received order"
    );
    println!("Warehouse received the goods without general purchasing or configuration access");
    let returned = saved(
        p.create_return(
            db,
            &buyer,
            COMPANY,
            &buy::NewGoodsReturn {
                order_id: Some(sent.id),
                reason: "Damaged fitting".into(),
                lines: vec![buy::ReturnLineInput {
                    order_line_id: sent.lines[0].id,
                    quantity: "0.5".into(),
                }],
            },
        )
        .await?,
    );
    forbidden(
        p.submit_return(db, &buyer, COMPANY, returned.id).await,
        "buyer posting a return without a rule",
    );
    crate::return_review::workflow::publish_rule(db, services, admin, COMPANY).await?;
    let pending = saved(p.submit_return(db, &buyer, COMPANY, returned.id).await?);
    assert!(pending.approval_pending);
    let posted = crate::return_review::workflow::vote(
        db,
        services,
        &reviewer,
        COMPANY,
        returned.id,
        true,
        "",
    )
    .await?;
    assert_eq!(posted.status, buy::ReturnStatus::Posted);
    println!("A separate approval released the purchase return");
    forbidden(
        w.configure_default_picking_location(db, &worker, COMPANY, Some("MAIN"))
            .await,
        "warehouse worker changing company defaults",
    );
    warehouse::run(services, db, &worker, admin, &requester).await?;
    println!("Warehouse transferred stock, picked goods and completed packing");
    account_help(db, ctx).await?;
    Ok(())
}

// The other user's matching draft lies between the two pages. Neither
// its existence nor its lines should be visible to the requester.
async fn request_reads(
    db: &mut Db,
    registry: &bilibi_agent_api::Registry,
    purchasing: &buy::Purchasing,
    requester: &Scope,
    input: &buy::NewRequest,
    mine: i64,
    another: i64,
) -> Result<()> {
    const LIST: &str = "supply_chain.purchasing.request.list";
    const GET: &str = "supply_chain.purchasing.request.get";
    for _ in 0..100 {
        saved(
            purchasing
                .create_request(db, requester, COMPANY, input)
                .await?,
        );
    }
    let mut query = json!({"company_id": COMPANY, "status": "draft", "search": "8 mm"});
    let first = registry
        .read(db, requester, LIST, &query)
        .await
        .expect("first page");
    let rows = first["result"]["records"].as_array().expect("request list");
    assert_eq!(first["result"]["total"], 101);
    assert_eq!(rows.len(), 100);
    assert!(rows
        .iter()
        .all(|row| row["id"] != mine && row["id"] != another));

    query["offset"] = json!(100);
    query["limit"] = json!(1);
    let last = registry
        .read(db, requester, LIST, &query)
        .await
        .expect("last page");
    assert_eq!(last["result"]["total"], 101);
    assert_eq!(last["result"]["records"][0]["id"], mine);
    query["search"] = json!("nonmatching description");
    query["offset"] = json!(0);
    let empty = registry
        .read(db, requester, LIST, &query)
        .await
        .expect("empty result");
    assert_eq!(empty["result"]["total"], 0);
    assert_eq!(empty["result"]["records"], json!([]));

    let lookup = |id: i64| json!({"company_id": COMPANY, "request_id": id});
    let detail = registry
        .read(db, requester, GET, &lookup(mine))
        .await
        .expect("own request");
    let record = &detail["result"]["record"];
    assert_eq!(record["id"], mine);
    assert_eq!(record["revision"], last["result"]["records"][0]["revision"]);
    assert_eq!(
        record["lines"][0]["description"],
        input.lines[0].description
    );
    assert_eq!(record["lines"][0]["unit"], "kg");
    assert!(matches!(
        registry.read(db, requester, GET, &lookup(another)).await,
        Err(bilibi_agent_api::Error::NotFound)
    ));
    Ok(())
}

async fn order_html(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    id: i64,
) -> Result<String> {
    Ok(pages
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
        .html)
}

/// The same buyer refused by the direct facade may ask a confirmer via
/// the reviewed operation. A repeat click must not notify twice.
async fn ask_to_confirm(db: &mut Db, ctx: &WalkthroughContext, order: &buy::Order) -> Result<()> {
    let accounts = ctx
        .services
        .get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = ctx
        .services
        .get::<bilibi_session::Sessions>("base/session.sessions")?;
    let login = accounts
        .login(
            db,
            "contractor@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let buyer = sessions.check(&**db.get().await?, &login.token).await?;
    let pages = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "order",
            scope: Some(&buyer),
            path: &HashMap::from([("id".into(), order.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let approvers = crate::order_approvers::OrderApprovers::add(&**db.get().await?).await?;
    let submit = json!({"type":"transition","action":"submit"});
    let mut counts = Vec::new();
    for event in [
        LiveInput::Refresh,
        LiveInput::Event(&submit),
        LiveInput::Event(&submit),
    ] {
        let view = page
            .update(LiveRequest {
                db,
                scope: &buyer,
                credential: &login.token,
                input: event,
            })
            .await?;
        assert!(!view.html.contains("Confirm order"));
        assert!(
            view.html.contains(if counts.is_empty() {
                "Send for approval"
            } else {
                "Waiting for confirmation"
            }),
            "{}",
            view.html
        );
        let count: i64 = db
            .get()
            .await?
            .query_one(
                "SELECT count(*) FROM notifications WHERE tenant_id=$1",
                &[&buyer.tenant()],
            )
            .await?
            .try_get(0)?;
        counts.push(count);
    }
    assert!(counts[1] > counts[0]);
    assert_eq!(counts[1], counts[2]);
    assert!(
        approvers
            .only_here(&**db.get().await?, "needs confirmation")
            .await?
    );
    let p = ctx.services.get::<buy::Purchasing>(buy::SERVICE)?;
    let asked = p
        .get_order(db, &buyer, COMPANY, order.id)
        .await?
        .ok_or(Error::NotFound)?;
    assert_eq!(asked.status, buy::OrderStatus::Draft);
    assert!(asked.confirmation_requested);
    assert!(asked.approval_request_id.is_none());
    Ok(())
}
