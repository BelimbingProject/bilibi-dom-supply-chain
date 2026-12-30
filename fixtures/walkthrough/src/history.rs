//! Who sees the History of each editable Supply Chain page, through the panel
//! the host mounts and the read AI connections use. The manager edits and may
//! not list audit logs, the viewer only reads, the auditor reads and lists
//! audit logs, the contractor edits in another company and the last person in
//! another tenant. Each line is `ok` or `FAIL`; the run fails if any check does.
use crate::{
    line, order_line, supplier, WalkthroughContext, COMPANY, MANAGER, OTHER_COMPANY, TENANT, VIEWER,
};
use bilibi_database::{Db, Error, Result};
use bilibi_session::Sessions;
use bilibi_supply_chain_purchasing as buy;
use bilibi_supply_chain_receiving as goods;
use bilibi_supply_chain_warehouse as stock;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;
use std::collections::HashMap;

const AUDITOR: i64 = 3;
const ELSEWHERE_TENANT: i64 = 2;
const ELSEWHERE_TENANT_USER: i64 = 5;
const CONTRACTOR: i64 = 7;
const AUDIT: &str = "admin.audit.log.list";
/// A unit price the order page shows and the receipt page does not.
const PRICE: &str = "13.5791";

macro_rules! kept {
    ($module:ident, $outcome:expr) => {
        match $outcome {
            $module::Outcome::Saved(record) => record,
            $module::Outcome::Refused(why) => panic!("{}", why.text()),
            $module::Outcome::CompanyArchived => panic!("unexpected archived company"),
        }
    };
}

#[derive(Default)]
struct Proof {
    failed: Vec<String>,
}

impl Proof {
    fn check(&mut self, label: String, ok: bool) {
        println!("{} {label}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.failed.push(label);
        }
    }
}

struct Reader {
    token: String,
    scope: Scope,
}

/// One page and a value only the History lists.
struct Page {
    name: &'static str,
    service: &'static str,
    operation: &'static str,
    id: Option<i64>,
    says: &'static str,
}

async fn sign_in(db: &mut Db, ctx: &WalkthroughContext, email: &str) -> Result<Reader> {
    let users = ctx
        .services
        .get::<bilibi_user::UserService>("core/user.accounts")?;
    let sessions = ctx.services.get::<Sessions>("base/session.sessions")?;
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(|_| Error::Internal)?;
    let scope = sessions.check(&**db.get().await?, &login.token).await?;
    Ok(Reader {
        token: login.token,
        scope,
    })
}

/// The History the host mounts on `page`, or the refusal.
async fn panel(
    db: &mut Db,
    ctx: &WalkthroughContext,
    reader: &Reader,
    page: &Page,
) -> Result<std::result::Result<String, Error>> {
    let history = ctx
        .services
        .get::<PageService<Scope, Error>>("base/audit_views.history")?;
    let address = match page.id {
        Some(id) => json!({"id": id.to_string()}),
        None => json!({}),
    };
    let path = HashMap::from([
        ("panel".to_owned(), "page-history".to_owned()),
        ("service".to_owned(), page.service.to_owned()),
        ("operation".to_owned(), page.operation.to_owned()),
        ("address".to_owned(), address.to_string()),
    ]);
    let mounted = history
        .0
        .mount(PageRequest {
            db,
            operation: "page",
            scope: Some(&reader.scope),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await;
    let mut panel = match mounted {
        Ok(Some(panel)) => panel,
        Ok(None) => return Ok(Err(Error::NotFound)),
        Err(error) => return Ok(Err(error)),
    };
    Ok(panel
        .update(LiveRequest {
            db,
            scope: &reader.scope,
            credential: &reader.token,
            input: LiveInput::Refresh,
        })
        .await
        .map(|body| body.html))
}

fn shows(trail: &std::result::Result<String, Error>, text: &str) -> bool {
    trail.as_ref().is_ok_and(|html| html.contains(text))
}

fn refused(trail: &std::result::Result<String, Error>) -> bool {
    matches!(
        trail,
        Err(Error::Forbidden | Error::NotFound | Error::Invalid)
    )
}

/// Gives an account `keys` beside the roles held, as an administrator would.
async fn allow(db: &Db, tenant: i64, user: i64, keys: &[&str], allowed: bool) -> Result<()> {
    for key in keys {
        db.get()
            .await?
            .execute(
                "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed) \
                 VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                &[&tenant, &user, key, &allowed],
            )
            .await?;
    }
    Ok(())
}

pub(super) async fn run(db: &mut Db, ctx: &WalkthroughContext) -> Result<()> {
    let services = &ctx.services;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let every: Vec<&str> = buy::CAPABILITIES
        .into_iter()
        .chain(goods::CAPABILITIES)
        .chain(stock::CAPABILITIES)
        .collect();
    let views = [
        buy::VIEW,
        buy::VIEW_REQUESTS,
        goods::VIEW,
        goods::VIEW_COSTS,
        stock::VIEW,
    ];
    allow(db, TENANT, MANAGER, &[AUDIT], false).await?;
    allow(db, TENANT, VIEWER, &views, true).await?;
    allow(db, TENANT, AUDITOR, &views, true).await?;
    allow(db, TENANT, AUDITOR, &[AUDIT], true).await?;
    allow(db, TENANT, CONTRACTOR, &every, true).await?;
    allow(db, ELSEWHERE_TENANT, ELSEWHERE_TENANT_USER, &every, true).await?;
    for (company, user) in [
        (COMPANY, VIEWER),
        (COMPANY, AUDITOR),
        (OTHER_COMPANY, CONTRACTOR),
    ] {
        // The fixture may already seat an account, which is refused and harmless.
        let _ = users.set_desk(db, &ctx.admin, company, user, true).await;
    }

    let pages = records(db, ctx).await?;
    let manager = sign_in(db, ctx, "manager@example.test").await?;
    let viewer = sign_in(db, ctx, "viewer@example.test").await?;
    let auditor = sign_in(db, ctx, "staff@example.test").await?;
    let contractor = sign_in(db, ctx, "contractor@example.test").await?;
    let outsider = sign_in(db, ctx, "manager@other.example.test").await?;

    let mut proof = Proof::default();
    let may_audit = bilibi_authz::holds(&**db.get().await?, &manager.scope, AUDIT).await?;
    proof.check("the editor may not list audit logs".into(), !may_audit);
    for page in &pages {
        let name = page.name;
        let mine = panel(db, ctx, &manager, page).await?;
        if !shows(&mine, page.says) {
            println!("     {name}: {mine:?}");
        }
        proof.check(
            format!("{name}: an editor without the audit permission sees the changes"),
            shows(&mine, page.says),
        );
        let theirs = panel(db, ctx, &viewer, page).await?;
        proof.check(
            format!("{name}: a person who may only view is refused"),
            refused(&theirs),
        );
        let audit = panel(db, ctx, &auditor, page).await?;
        proof.check(
            format!("{name}: the audit permission still opens it"),
            shows(&audit, page.says),
        );
        let company = panel(db, ctx, &contractor, page).await?;
        proof.check(
            format!("{name}: an editor in another company sees none of it"),
            !shows(&company, page.says) && (page.id.is_none() || refused(&company)),
        );
        let tenant = panel(db, ctx, &outsider, page).await?;
        proof.check(
            format!("{name}: an editor in another tenant sees none of it"),
            !shows(&tenant, page.says) && (page.id.is_none() || refused(&tenant)),
        );
    }

    let find = |name: &str| {
        pages
            .iter()
            .find(|page| page.name == name)
            .ok_or(Error::Internal)
    };
    let p = services.get::<buy::Purchasing>(buy::SERVICE)?;
    let r = services.get::<goods::Receiving>(goods::SERVICE)?;
    let w = services.get::<stock::Warehouse>(stock::SERVICE)?;
    let id = |name: &str| find(name)?.id.ok_or(Error::Internal);
    let opens = p
        .get_order(db, &viewer.scope, COMPANY, id("purchase order")?)
        .await?
        .is_some()
        && r.get_receipt(db, &viewer.scope, COMPANY, id("goods receipt")?)
            .await?
            .is_some()
        && w.get_transfer_order(db, &viewer.scope, COMPANY, id("transfer order")?)
            .await?
            .is_some();
    proof.check(
        "the refused viewer can still open the records".into(),
        opens,
    );

    let order = panel(db, ctx, &manager, find("purchase order")?).await?;
    proof.check(
        "purchase order: the line's price is listed".into(),
        shows(&order, PRICE),
    );
    let receipt = panel(db, ctx, &manager, find("goods receipt")?).await?;
    proof.check(
        "goods receipt: the price the page does not show stays out".into(),
        receipt.is_ok() && !shows(&receipt, PRICE),
    );
    let transfer = panel(db, ctx, &manager, find("transfer order")?).await?;
    proof.check(
        "transfer order: a removed line is listed".into(),
        shows(&transfer, "HIST-OLD-LINE"),
    );
    let other = Page {
        name: "suppliers of the other company",
        says: "HIST-OTHER-SUPPLIER",
        ..*find("suppliers")?
    };
    let company = panel(db, ctx, &contractor, &other).await?;
    proof.check(
        "suppliers: the other company's editor sees their own supplier only".into(),
        shows(&company, other.says) && !shows(&company, "HIST-SUPPLIER-RENAMED"),
    );

    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let order_id = id("purchase order")?;
    let input = json!({"page": format!("/supply-chain/purchase-orders/{order_id}")});
    let key = "base.audit_views.record.history";
    let read = registry.read(db, &manager.scope, key, &input).await;
    proof.check(
        "AI Connect: the editor reads the order's History".into(),
        read.is_ok_and(|answer| answer["result"].to_string().contains("HIST-PO-LINE")),
    );
    let read = registry.read(db, &viewer.scope, key, &input).await;
    proof.check(
        "AI Connect: the viewer does not".into(),
        !read.is_ok_and(|answer| answer["result"].to_string().contains("HIST-PO-LINE")),
    );

    // One edit permission is enough, and only on the pages it edits.
    allow(db, TENANT, VIEWER, &[stock::PACK], true).await?;
    for (name, may) in [
        ("picking list", true),
        ("packing list", true),
        ("transfer order", false),
        ("purchase order", false),
    ] {
        let page = find(name)?;
        let theirs = panel(db, ctx, &viewer, page).await?;
        let ok = if may {
            shows(&theirs, page.says)
        } else {
            refused(&theirs)
        };
        let verdict = if may { "sees it" } else { "is refused" };
        proof.check(format!("{name}: a packer {verdict}"), ok);
    }

    if proof.failed.is_empty() {
        println!("Every History check passed.");
        Ok(())
    } else {
        println!("{} History check(s) failed.", proof.failed.len());
        Err(Error::Internal)
    }
}

/// Makes and then changes one record of every editable page, as the manager.
async fn records(db: &mut Db, ctx: &WalkthroughContext) -> Result<Vec<Page>> {
    let services = &ctx.services;
    let manager = &ctx.manager;
    let p = services.get::<buy::Purchasing>(buy::SERVICE)?;
    let r = services.get::<goods::Receiving>(goods::SERVICE)?;
    let w = services.get::<stock::Warehouse>(stock::SERVICE)?;

    let vendor = kept!(
        buy,
        p.create_supplier(db, manager, COMPANY, &supplier("HIST", "History Supplier"))
            .await?
    );
    let changes = buy::SupplierChanges {
        name: Some("HIST-SUPPLIER-RENAMED".into()),
        ..Default::default()
    };
    kept!(
        buy,
        p.update_supplier(db, manager, COMPANY, vendor.id, &changes)
            .await?
    );
    kept!(
        buy,
        p.create_supplier(
            db,
            &ctx.admin,
            OTHER_COMPANY,
            &supplier("ELSE", "Other Supplier")
        )
        .await?
    );
    let other = p
        .list_suppliers(db, &ctx.admin, OTHER_COMPANY, false)
        .await?
        .into_iter()
        .find(|supplier| supplier.code == "ELSE")
        .ok_or(Error::Internal)?;
    let changes = buy::SupplierChanges {
        name: Some("HIST-OTHER-SUPPLIER".into()),
        ..Default::default()
    };
    kept!(
        buy,
        p.update_supplier(db, &ctx.admin, OTHER_COMPANY, other.id, &changes)
            .await?
    );

    let agreement = kept!(
        buy,
        p.create_price_agreement(
            db,
            manager,
            COMPANY,
            &buy::NewPriceAgreement {
                supplier_id: Some(vendor.id),
                external_item_ref: "HIST-ITEM".into(),
                currency_code: "MYR".into(),
                min_quantity: "0".into(),
                unit_price: "7".into(),
                effective_on: "2026-01-01".into(),
                active: true,
                ..Default::default()
            },
        )
        .await?
    );
    let changes = buy::PriceAgreementChanges {
        unit_price: Some("7.25".into()),
        ..Default::default()
    };
    kept!(
        buy,
        p.update_price_agreement(db, manager, COMPANY, agreement.id, &changes)
            .await?
    );

    let forwarder = kept!(
        buy,
        p.create_forwarder(
            db,
            manager,
            COMPANY,
            &buy::NewForwarder {
                code: "HIST-FWD".into(),
                name: "History Forwarder".into(),
                ..Default::default()
            },
        )
        .await?
    );
    let changes = buy::ForwarderChanges {
        name: Some("HIST-FORWARDER-RENAMED".into()),
        ..Default::default()
    };
    kept!(
        buy,
        p.update_forwarder(db, manager, COMPANY, forwarder.id, &changes)
            .await?
    );

    let request = kept!(
        buy,
        p.create_request(
            db,
            manager,
            COMPANY,
            &buy::NewRequest {
                title: "History request".into(),
                currency_code: "MYR".into(),
                lines: vec![line("History line", "2", "pcs")],
                ..Default::default()
            },
        )
        .await?
    );
    let changes = buy::RequestChanges {
        title: Some("HIST-REQUEST-RENAMED".into()),
        ..Default::default()
    };
    kept!(
        buy,
        p.update_request(db, manager, COMPANY, request.id, &changes)
            .await?
    );

    let order = kept!(
        buy,
        p.create_order(
            db,
            manager,
            COMPANY,
            &buy::NewOrder {
                supplier_id: Some(vendor.id),
                currency_code: "MYR".into(),
                lines: vec![order_line("HIST-PO-LINE", "10", "pcs", PRICE, None)],
                ..Default::default()
            },
        )
        .await?
    );
    let changes = buy::OrderChanges {
        reference: Some("HIST-PO-REF".into()),
        ..Default::default()
    };
    kept!(
        buy,
        p.update_order(db, manager, COMPANY, order.id, &changes)
            .await?
    );
    kept!(buy, p.submit_order(db, manager, COMPANY, order.id).await?);
    let order = kept!(buy, p.send_order(db, manager, COMPANY, order.id).await?);

    kept!(goods, r.configure(db, manager, COMPANY, "7.5").await?);
    let received = |quantity: &str| {
        vec![goods::NewReceiptLine {
            order_line_id: order.lines[0].id,
            received_quantity: quantity.into(),
            ..Default::default()
        }]
    };
    let receipt = kept!(
        goods,
        r.create_receipt(
            db,
            manager,
            COMPANY,
            &goods::NewReceipt {
                order_id: order.id,
                lines: received("4"),
                ..Default::default()
            },
        )
        .await?
    );
    let changes = goods::ReceiptChanges {
        supplier_reference: Some("HIST-GRN-REF".into()),
        lines: Some(received("5")),
        ..Default::default()
    };
    kept!(
        goods,
        r.update_receipt(db, manager, COMPANY, receipt.id, &changes)
            .await?
    );
    kept!(
        goods,
        r.post_receipt(db, manager, COMPANY, receipt.id).await?
    );

    let landed = kept!(
        goods,
        r.create_landed_cost(
            db,
            manager,
            COMPANY,
            &goods::NewLandedCost {
                currency_code: "MYR".into(),
                reference: "HIST-LANDED".into(),
                receipt_ids: vec![receipt.id],
                charges: vec![goods::NewLandedCostCharge {
                    description: "HIST-FREIGHT".into(),
                    charge_type: "freight".into(),
                    currency_code: "MYR".into(),
                    amount: "30".into(),
                    allocation_method: "value".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?
    );
    kept!(
        goods,
        r.post_landed_cost(db, manager, COMPANY, landed.id).await?
    );

    let goods_return = kept!(
        buy,
        p.create_return(
            db,
            manager,
            COMPANY,
            &buy::NewGoodsReturn {
                order_id: Some(order.id),
                reason: "HIST-RETURN".into(),
                lines: vec![buy::ReturnLineInput {
                    order_line_id: order.lines[0].id,
                    quantity: "1".into(),
                }],
            },
        )
        .await?
    );
    kept!(
        buy,
        p.submit_return(db, manager, COMPANY, goods_return.id)
            .await?
    );

    kept!(
        stock,
        w.configure_in_transit_location(db, manager, COMPANY, Some("HIST-TRANSIT"))
            .await?
    );
    let transfer_line = |item: &str| {
        vec![stock::NewTransferOrderLine {
            item_ref: item.into(),
            unit: "pcs".into(),
            ordered_quantity: "3".into(),
            ..Default::default()
        }]
    };
    let transfer = kept!(
        stock,
        w.create_transfer_order(
            db,
            manager,
            COMPANY,
            &stock::NewTransferOrder {
                source_location_code: "MAIN".into(),
                destination_location_code: "EAST".into(),
                lines: transfer_line("HIST-OLD-LINE"),
                ..Default::default()
            },
        )
        .await?
    );
    let changes = stock::TransferOrderChanges {
        notes: Some("HIST-TRANSFER".into()),
        lines: Some(transfer_line("HIST-NEW-LINE")),
        ..Default::default()
    };
    kept!(
        stock,
        w.update_transfer_order(db, manager, COMPANY, transfer.id, &changes)
            .await?
    );

    kept!(
        stock,
        w.configure_default_picking_location(db, manager, COMPANY, Some("HIST-BAY"))
            .await?
    );
    let picking = kept!(
        stock,
        w.create_picking_list(
            db,
            manager,
            COMPANY,
            &stock::NewPickingList {
                warehouse_location_code: "MAIN".into(),
                lines: vec![stock::NewPickingListLine {
                    item_ref: "HIST-PICK-ITEM".into(),
                    unit: "pcs".into(),
                    requested_quantity: "2".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?
    );
    let changes = stock::PickingListChanges {
        reference: Some("HIST-PICKING".into()),
        ..Default::default()
    };
    let picking = kept!(
        stock,
        w.update_picking_list(db, manager, COMPANY, picking.id, &changes)
            .await?
    );
    let picked = kept!(
        stock,
        w.confirm_pick(
            db,
            manager,
            COMPANY,
            picking.id,
            &stock::ConfirmPickInput {
                allocations: vec![stock::NewPickAllocation {
                    picking_list_line_id: picking.lines[0].id,
                    lot_code: "HIST-LOT".into(),
                    quantity: "2".into(),
                }],
                short_picks: Vec::new(),
            },
        )
        .await?
    );
    let packing = kept!(
        stock,
        w.create_packing_list(
            db,
            manager,
            COMPANY,
            &stock::NewPackingList {
                picking_list_id: picked.id,
                packages: vec![stock::NewPackingPackage {
                    package_type: "box".into(),
                    lines: vec![stock::NewPackingPackageLine {
                        picking_allocation_id: picked.allocations[0].id,
                        quantity: "2".into(),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await?
    );
    let changes = stock::PackingListChanges {
        ship_to: Some("HIST-SHIPTO".into()),
        ..Default::default()
    };
    kept!(
        stock,
        w.update_packing_list(db, manager, COMPANY, packing.id, &changes)
            .await?
    );

    const BUY: &str = "supply_chain/purchasing.pages";
    const GOODS: &str = "supply_chain/receiving.pages";
    const STOCK: &str = "supply_chain/warehouse.pages";
    let page = |name, service, operation, id, says| Page {
        name,
        service,
        operation,
        id,
        says,
    };
    Ok(vec![
        page("suppliers", BUY, "suppliers", None, "HIST-SUPPLIER-RENAMED"),
        page("price agreements", BUY, "prices", None, "HIST-ITEM"),
        page(
            "delivery notices",
            BUY,
            "deliveries",
            None,
            "HIST-FORWARDER-RENAMED",
        ),
        page(
            "purchase request",
            BUY,
            "request",
            Some(request.id),
            "HIST-REQUEST-RENAMED",
        ),
        page(
            "purchase order",
            BUY,
            "order",
            Some(order.id),
            "HIST-PO-LINE",
        ),
        page(
            "purchase return",
            BUY,
            "return",
            Some(goods_return.id),
            "HIST-RETURN",
        ),
        page("goods receipts", GOODS, "receipts", None, "7.5"),
        page(
            "goods receipt",
            GOODS,
            "receipt",
            Some(receipt.id),
            "HIST-GRN-REF",
        ),
        page(
            "landed cost",
            GOODS,
            "landed_cost",
            Some(landed.id),
            "HIST-FREIGHT",
        ),
        page("transfer orders", STOCK, "orders", None, "HIST-TRANSIT"),
        page(
            "transfer order",
            STOCK,
            "order",
            Some(transfer.id),
            "HIST-TRANSFER",
        ),
        page("picking lists", STOCK, "picking_lists", None, "HIST-BAY"),
        page(
            "picking list",
            STOCK,
            "picking_list",
            Some(picking.id),
            "HIST-PICKING",
        ),
        page(
            "packing list",
            STOCK,
            "packing_list",
            Some(packing.id),
            "HIST-SHIPTO",
        ),
    ])
}
