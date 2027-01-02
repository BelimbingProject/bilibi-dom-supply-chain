//! Attachment lists never show another company's or tenant's file as readable:
//! the purchase-request and goods-receipt pages mark a readable file with its
//! download link, a pending file "Checking file…" and a missing file
//! "Unavailable", in the order stored. The batch Media read refuses another
//! company's file and another tenant's file for a reader allowed only in one
//! company of one tenant.
use bilibi_database::{Db, Error, Result};
use bilibi_media::{Attachment, AttachmentSubject, Media, Rules, Upload};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, NewRequest, NewRequestLine, NewSupplier, Outcome, Purchasing,
};
use bilibi_supply_chain_receiving as goods;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{PageRequest, PageService};
use std::collections::HashMap;

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const OTHER_COMPANY: i64 = 2;
const OTHER_TENANT: i64 = 2;
const OTHER_TENANT_COMPANY: i64 = 100;
const MANAGER: i64 = 1;
const READER: i64 = 3;
const OTHER_USER: i64 = 5;
const MISSING: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn check(ok: bool, step: &str) -> Result<()> {
    if ok {
        println!("{step}: ok");
        Ok(())
    } else {
        eprintln!("{step}: FAIL");
        Err(Error::Internal)
    }
}

async fn grant(db: &mut Db, tenant: i64, user: i64, company: i64, keys: &[&str]) -> Result<()> {
    let client = db.get().await?;
    client
        .execute(
            "INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            &[&tenant, &user, &company],
        )
        .await?;
    for key in keys {
        client
            .execute(
                "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed) \
                 VALUES($1,$2,$3,true) ON CONFLICT (tenant_id,user_id,capability) DO UPDATE SET is_allowed=true",
                &[&tenant, &user, key],
            )
            .await?;
    }
    Ok(())
}

async fn request(
    db: &mut Db,
    purchasing: &Purchasing,
    scope: &Scope,
    company: i64,
    title: &str,
) -> Result<bilibi_supply_chain_purchasing::Request> {
    match purchasing
        .create_request(
            db,
            scope,
            company,
            &NewRequest {
                title: title.into(),
                currency_code: "MYR".into(),
                lines: vec![NewRequestLine {
                    description: "Attachment proof item".into(),
                    quantity: "1".into(),
                    unit: "unit".into(),
                    estimated_unit_price: "1".into(),
                    ..NewRequestLine::default()
                }],
                ..NewRequest::default()
            },
        )
        .await?
    {
        Outcome::Saved(record) => Ok(record),
        _ => Err(Error::Invalid),
    }
}

async fn receipt(
    db: &mut Db,
    purchasing: &Purchasing,
    receiving: &goods::Receiving,
    scope: &Scope,
    company: i64,
    supplier_code: &str,
) -> Result<goods::Receipt> {
    let supplier = match purchasing
        .create_supplier(
            db,
            scope,
            company,
            &NewSupplier {
                code: supplier_code.into(),
                name: format!("Attachment proof {supplier_code}"),
                ..NewSupplier::default()
            },
        )
        .await?
    {
        Outcome::Saved(record) => record,
        _ => return Err(Error::Invalid),
    };
    let order = match purchasing
        .create_order(
            db,
            scope,
            company,
            &NewOrder {
                supplier_id: Some(supplier.id),
                currency_code: "MYR".into(),
                lines: vec![NewOrderLine {
                    description: "Attachment proof item".into(),
                    quantity: "10".into(),
                    unit: "unit".into(),
                    unit_price: "1".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?
    {
        Outcome::Saved(record) => record,
        _ => return Err(Error::Invalid),
    };
    if !matches!(
        purchasing
            .submit_order(db, scope, company, order.id)
            .await?,
        Outcome::Saved(_)
    ) || !matches!(
        purchasing.send_order(db, scope, company, order.id).await?,
        Outcome::Saved(_)
    ) {
        return Err(Error::Invalid);
    }
    match receiving
        .create_receipt(
            db,
            scope,
            company,
            &goods::NewReceipt {
                order_id: order.id,
                supplier_reference: "Delivery note".into(),
                lines: vec![goods::NewReceiptLine {
                    order_line_id: order.lines[0].id,
                    received_quantity: "1".into(),
                    rejected_quantity: "0".into(),
                    ..goods::NewReceiptLine::default()
                }],
                ..goods::NewReceipt::default()
            },
        )
        .await?
    {
        goods::Outcome::Saved(record) => Ok(record),
        _ => Err(Error::Invalid),
    }
}

async fn upload(
    media: &Media,
    db: &mut Db,
    scope: &Scope,
    kind: &str,
    subject_id: i64,
    name: &str,
) -> Result<Attachment> {
    let subject = subject_id.to_string();
    media
        .upload_attachment(
            db,
            scope,
            AttachmentSubject { kind, id: &subject },
            Upload {
                filename: name.into(),
                bytes: format!("{name}\n").into_bytes(),
            },
            Rules::default(),
        )
        .await
        .map_err(|error| {
            eprintln!("attachment proof upload {name}: {error}");
            Error::Invalid
        })
}

async fn attach_request(
    db: &mut Db,
    tenant: i64,
    company: i64,
    request_id: i64,
    public_id: &str,
    name: &str,
) -> Result<()> {
    db.get()
        .await?
        .execute(
            "INSERT INTO supply_chain_purchasing_request_attachments\
             (tenant_id, company_id, request_id, public_id, name) VALUES($1,$2,$3,$4,$5)",
            &[&tenant, &company, &request_id, &public_id, &name],
        )
        .await?;
    Ok(())
}

async fn attach_receipt(
    db: &mut Db,
    tenant: i64,
    company: i64,
    receipt_id: i64,
    public_id: &str,
    name: &str,
) -> Result<()> {
    db.get()
        .await?
        .execute(
            "INSERT INTO supply_chain_receiving_receipt_attachments\
             (tenant_id, company_id, receipt_id, public_id, name) VALUES($1,$2,$3,$4,$5)",
            &[&tenant, &company, &receipt_id, &public_id, &name],
        )
        .await?;
    Ok(())
}

async fn pending(db: &mut Db, tenant: i64, public_id: &str) -> Result<()> {
    let changed = db
        .get()
        .await?
        .execute(
            "UPDATE base_media_assets SET scan_state='pending' \
             WHERE id=(SELECT media_asset_id FROM base_media_attachments \
                        WHERE tenant_id=$1 AND public_id=$2)",
            &[&tenant, &public_id],
        )
        .await?;
    check(changed == 1, "one attachment marked pending")
}

async fn authenticate(
    authentication: &Authentication,
    client: &tokio_postgres::Client,
    tenant: i64,
    user: i64,
) -> Result<Scope> {
    authentication
        .authenticate(client, tenant, user, "walkthrough".into())
        .await
}

async fn page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    service: &str,
    operation: &'static str,
    id: i64,
) -> Result<String> {
    let pages = services.get::<PageService<Scope, Error>>(service)?;
    let path = HashMap::from([("id".to_owned(), id.to_string())]);
    let query = HashMap::new();
    let body = bilibi_database::page_load::during(
        true,
        pages.0.render(PageRequest {
            db,
            scope: Some(scope),
            operation,
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        }),
    )
    .await?;
    Ok(body.html)
}

fn shows_in_order(html: &str, names: &[&str]) -> bool {
    let mut at = 0;
    for name in names {
        match html[at..].find(name) {
            Some(found) => at += found + name.len(),
            None => return false,
        }
    }
    true
}

fn is_unavailable(html: &str, public_id: &str, name: &str) -> bool {
    html.contains(&format!("{name} — Unavailable"))
        && !html.contains(&format!("/media/attachments/{public_id}"))
}

fn is_readable(html: &str, public_id: &str) -> bool {
    html.contains(&format!("/media/attachments/{public_id}"))
}

fn is_pending(html: &str, public_id: &str, name: &str) -> bool {
    html.contains(&format!("{name} — Checking file…"))
        && !html.contains(&format!("/media/attachments/{public_id}"))
}

fn denied(result: &bilibi_media::Result<Attachment>) -> bool {
    matches!(
        result,
        Err(bilibi_media::Error::Database(
            bilibi_database::Error::Forbidden
        ))
    )
}

pub(crate) async fn run(db: &mut Db, services: &Services) -> Result<()> {
    let purchasing = services.get::<Purchasing>(bilibi_supply_chain_purchasing::SERVICE)?;
    let receiving = services.get::<goods::Receiving>(goods::SERVICE)?;
    let media = services.get::<Media>("base/media.store")?;
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    grant(
        db,
        TENANT,
        READER,
        COMPANY,
        &[
            bilibi_supply_chain_purchasing::VIEW,
            bilibi_supply_chain_purchasing::VIEW_REQUESTS,
            goods::VIEW,
        ],
    )
    .await?;
    grant(
        db,
        OTHER_TENANT,
        OTHER_USER,
        OTHER_TENANT_COMPANY,
        &[
            bilibi_supply_chain_purchasing::VIEW,
            bilibi_supply_chain_purchasing::VIEW_REQUESTS,
            bilibi_supply_chain_purchasing::MANAGE_REQUESTS,
        ],
    )
    .await?;
    let check_client = bilibi_walkthrough_fixture::checking().await?;
    let manager = authenticate(&authentication, &check_client, TENANT, MANAGER).await?;
    let reader = authenticate(&authentication, &check_client, TENANT, READER).await?;
    let other = authenticate(&authentication, &check_client, OTHER_TENANT, OTHER_USER).await?;

    let own_request = request(db, &purchasing, &manager, COMPANY, "Attachment proof").await?;
    let foreign_request = request(
        db,
        &purchasing,
        &manager,
        OTHER_COMPANY,
        "Foreign company attachment proof",
    )
    .await?;
    let other_request = request(
        db,
        &purchasing,
        &other,
        OTHER_TENANT_COMPANY,
        "Other tenant attachment proof",
    )
    .await?;
    let own_receipt = receipt(
        db,
        &purchasing,
        &receiving,
        &manager,
        COMPANY,
        "ATT-PROOF-1",
    )
    .await?;
    let foreign_receipt = receipt(
        db,
        &purchasing,
        &receiving,
        &manager,
        OTHER_COMPANY,
        "ATT-PROOF-2",
    )
    .await?;

    let req_own = upload(
        &media,
        db,
        &manager,
        "supply_chain.purchase_request",
        own_request.id,
        "ATT-REQ-OWN.txt",
    )
    .await?;
    let req_pending = upload(
        &media,
        db,
        &manager,
        "supply_chain.purchase_request",
        own_request.id,
        "ATT-REQ-PENDING.txt",
    )
    .await?;
    let req_foreign_company = upload(
        &media,
        db,
        &manager,
        "supply_chain.purchase_request",
        foreign_request.id,
        "ATT-REQ-FOREIGN-COMPANY.txt",
    )
    .await?;
    let req_foreign_tenant = upload(
        &media,
        db,
        &other,
        "supply_chain.purchase_request",
        other_request.id,
        "ATT-REQ-FOREIGN-TENANT.txt",
    )
    .await?;
    pending(db, TENANT, &req_pending.public_id).await?;
    attach_request(
        db,
        TENANT,
        COMPANY,
        own_request.id,
        &req_own.public_id,
        "ATT-REQ-OWN.txt",
    )
    .await?;
    attach_request(
        db,
        TENANT,
        COMPANY,
        own_request.id,
        &req_pending.public_id,
        "ATT-REQ-PENDING.txt",
    )
    .await?;
    attach_request(
        db,
        TENANT,
        COMPANY,
        own_request.id,
        MISSING,
        "ATT-REQ-MISSING.txt",
    )
    .await?;
    attach_request(
        db,
        TENANT,
        OTHER_COMPANY,
        foreign_request.id,
        &req_foreign_company.public_id,
        "ATT-REQ-FOREIGN-COMPANY.txt",
    )
    .await?;
    attach_request(
        db,
        OTHER_TENANT,
        OTHER_TENANT_COMPANY,
        other_request.id,
        &req_foreign_tenant.public_id,
        "ATT-REQ-FOREIGN-TENANT.txt",
    )
    .await?;
    let client = db.get().await?;
    let batch = media
        .inspect_readable_attachments(
            &**client,
            &reader,
            &[
                &req_own.public_id,
                &req_pending.public_id,
                &req_foreign_company.public_id,
                &req_foreign_tenant.public_id,
                MISSING,
            ],
        )
        .await;
    check(
        batch.len() == 5,
        "batch inspection answers every requested file",
    )?;
    check(
        matches!(&batch[0], Ok(file) if file.public_id == req_own.public_id),
        "purchase request batch: the reader's own file is readable",
    )?;
    check(
        matches!(&batch[1], Err(bilibi_media::Error::ScanPending)),
        "purchase request batch: a pending file is pending",
    )?;
    check(
        denied(&batch[2]),
        "purchase request batch: another company's file is refused",
    )?;
    check(
        matches!(&batch[3], Err(bilibi_media::Error::NotFound)),
        "purchase request batch: another tenant's file is not found",
    )?;
    check(
        matches!(&batch[4], Err(bilibi_media::Error::NotFound)),
        "purchase request batch: a missing file is not found",
    )?;
    let foreign_tenant_as_manager = media
        .inspect_readable_attachments(&**client, &manager, &[&req_foreign_tenant.public_id])
        .await;
    check(
        matches!(
            foreign_tenant_as_manager.as_slice(),
            [Err(bilibi_media::Error::NotFound)]
        ),
        "purchase request batch: another tenant's file is not found for the manager",
    )?;
    let html = page(
        db,
        services,
        &reader,
        "supply_chain/purchasing.pages",
        "request",
        own_request.id,
    )
    .await?;
    check(
        is_readable(&html, &req_own.public_id),
        "purchase request page: the reader's own file is readable",
    )?;
    check(
        is_pending(&html, &req_pending.public_id, "ATT-REQ-PENDING.txt"),
        "purchase request page: a pending file shows Checking file…",
    )?;
    check(
        is_unavailable(&html, MISSING, "ATT-REQ-MISSING.txt"),
        "purchase request page: a missing file is unavailable",
    )?;
    check(
        shows_in_order(
            &html,
            &[
                "ATT-REQ-OWN.txt",
                "ATT-REQ-PENDING.txt",
                "ATT-REQ-MISSING.txt",
            ],
        ),
        "purchase request page: attachments keep their stored order",
    )?;

    let rec_own = upload(
        &media,
        db,
        &manager,
        "supply_chain.goods_receipt",
        own_receipt.id,
        "ATT-REC-OWN.txt",
    )
    .await?;
    let rec_pending = upload(
        &media,
        db,
        &manager,
        "supply_chain.goods_receipt",
        own_receipt.id,
        "ATT-REC-PENDING.txt",
    )
    .await?;
    let rec_foreign_company = upload(
        &media,
        db,
        &manager,
        "supply_chain.goods_receipt",
        foreign_receipt.id,
        "ATT-REC-FOREIGN-COMPANY.txt",
    )
    .await?;
    let rec_foreign_tenant = upload(
        &media,
        db,
        &other,
        "supply_chain.purchase_request",
        other_request.id,
        "ATT-REC-FOREIGN-TENANT.txt",
    )
    .await?;
    pending(db, TENANT, &rec_pending.public_id).await?;
    attach_receipt(
        db,
        TENANT,
        COMPANY,
        own_receipt.id,
        &rec_own.public_id,
        "ATT-REC-OWN.txt",
    )
    .await?;
    attach_receipt(
        db,
        TENANT,
        COMPANY,
        own_receipt.id,
        &rec_pending.public_id,
        "ATT-REC-PENDING.txt",
    )
    .await?;
    attach_receipt(
        db,
        TENANT,
        COMPANY,
        own_receipt.id,
        MISSING,
        "ATT-REC-MISSING.txt",
    )
    .await?;
    attach_receipt(
        db,
        TENANT,
        OTHER_COMPANY,
        foreign_receipt.id,
        &rec_foreign_company.public_id,
        "ATT-REC-FOREIGN-COMPANY.txt",
    )
    .await?;
    let client = db.get().await?;
    let batch = media
        .inspect_readable_attachments(
            &**client,
            &reader,
            &[
                &rec_own.public_id,
                &rec_pending.public_id,
                &rec_foreign_company.public_id,
                &rec_foreign_tenant.public_id,
                MISSING,
            ],
        )
        .await;
    check(
        batch.len() == 5,
        "receipt batch inspection answers every requested file",
    )?;
    check(
        matches!(&batch[0], Ok(file) if file.public_id == rec_own.public_id),
        "goods receipt batch: the reader's own file is readable",
    )?;
    check(
        matches!(&batch[1], Err(bilibi_media::Error::ScanPending)),
        "goods receipt batch: a pending file is pending",
    )?;
    check(
        denied(&batch[2]),
        "goods receipt batch: another company's file is refused",
    )?;
    check(
        matches!(&batch[3], Err(bilibi_media::Error::NotFound)),
        "goods receipt batch: another tenant's file is not found",
    )?;
    check(
        matches!(&batch[4], Err(bilibi_media::Error::NotFound)),
        "goods receipt batch: a missing file is not found",
    )?;
    let foreign_tenant_as_manager = media
        .inspect_readable_attachments(&**client, &manager, &[&rec_foreign_tenant.public_id])
        .await;
    check(
        matches!(
            foreign_tenant_as_manager.as_slice(),
            [Err(bilibi_media::Error::NotFound)]
        ),
        "goods receipt batch: another tenant's file is not found for the manager",
    )?;
    let html = page(
        db,
        services,
        &reader,
        "supply_chain/receiving.pages",
        "receipt",
        own_receipt.id,
    )
    .await?;
    check(
        is_readable(&html, &rec_own.public_id),
        "goods receipt page: the reader's own file is readable",
    )?;
    check(
        is_pending(&html, &rec_pending.public_id, "ATT-REC-PENDING.txt"),
        "goods receipt page: a pending file shows Checking file…",
    )?;
    check(
        is_unavailable(&html, MISSING, "ATT-REC-MISSING.txt"),
        "goods receipt page: a missing file is unavailable",
    )?;
    check(
        shows_in_order(
            &html,
            &[
                "ATT-REC-OWN.txt",
                "ATT-REC-PENDING.txt",
                "ATT-REC-MISSING.txt",
            ],
        ),
        "goods receipt page: attachments keep their stored order",
    )?;
    Ok(())
}
