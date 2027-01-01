//! Partial delivery, document replacement and download, and notification eligibility.
use super::{check, COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_supply_chain_purchasing::{
    DeliveryChanges, DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, Outcome, Purchasing,
    Refusal,
};
use bilibi_tenancy::{PortalScope, Scope};
use tokio::io::AsyncReadExt;

pub(super) async fn run(
    purchasing: &Purchasing,
    db: &mut Db,
    client: &tokio_postgres::Client,
    portal_a: &PortalScope,
    portal_b: &PortalScope,
    manager: &Scope,
    notice: &DeliveryNotice,
) -> Result<()> {
    check(
        notice.lines[0].quantity < notice.lines[0].ordered,
        "the delivery notice covers part of the order line",
    )?;
    check(
        matches!(
            purchasing
                .portal_upload_notice_document(
                    db,
                    portal_b,
                    notice.id,
                    DeliveryDocumentKind::DeliveryNote,
                    pdf("other"),
                )
                .await,
            Err(Error::NotFound)
        ),
        "the second supplier cannot attach a document to the notice",
    )?;
    check(
        matches!(
            purchasing
                .portal_upload_notice_document(
                    db,
                    portal_a,
                    notice.id,
                    DeliveryDocumentKind::PackingList,
                    bilibi_media::Upload {
                        filename: "invalid.pdf".into(),
                        bytes: b"plain text".to_vec()
                    },
                )
                .await,
            Err(Error::Refused(_))
        ),
        "a text upload named as a PDF is refused",
    )?;
    for kind in DeliveryDocumentKind::ALL {
        check(
            matches!(
                purchasing
                    .portal_upload_notice_document(
                        db,
                        portal_a,
                        notice.id,
                        kind,
                        pdf(kind.as_str()),
                    )
                    .await?,
                Outcome::Saved(_)
            ),
            &format!("supplier uploaded {}", kind.as_str()),
        )?;
    }
    // Simulate the scanner verdict without creating or storing a harmful file.
    let marked = client
        .execute(
            "UPDATE base_media_assets asset SET scan_state='infected'
         FROM base_media_attachments attachment, supply_chain_purchasing_delivery_notices notice
         WHERE notice.tenant_id=$1 AND notice.id=$2
           AND attachment.tenant_id=notice.tenant_id
           AND attachment.public_id=notice.documents->>'packing_list'
           AND asset.tenant_id=attachment.tenant_id AND asset.id=attachment.media_asset_id",
            &[&TENANT, &notice.id],
        )
        .await?;
    check(
        marked == 1,
        "the proof marks the packing list as quarantined",
    )?;
    let mut edits = DeliveryChanges {
        expected_version: Some(
            purchasing
                .portal_supplier_notice(db, portal_a, notice.id)
                .await?
                .ok_or(Error::Internal)?
                .version,
        ),
        expected_on: Some("2028-02-29".into()),
        ..DeliveryChanges::default()
    };
    check(
        matches!(
            purchasing
                .portal_submit_notice(db, portal_a, notice.id, &edits)
                .await?,
            Outcome::Refused(Refusal::DeliveryDocumentQuarantined)
        ) && purchasing
            .portal_supplier_notice(db, portal_a, notice.id)
            .await?
            .is_some_and(|saved| {
                saved.status == DeliveryStatus::Draft && saved.expected_on == notice.expected_on
            }),
        "submission refuses a quarantined PDF and keeps the notice in draft",
    )?;
    check(
        matches!(
            purchasing
                .portal_upload_notice_document(
                    db,
                    portal_a,
                    notice.id,
                    DeliveryDocumentKind::PackingList,
                    pdf("replacement"),
                )
                .await?,
            Outcome::Saved(_)
        ),
        "supplier replaced the packing list",
    )?;
    edits.expected_version = Some(
        purchasing
            .portal_supplier_notice(db, portal_a, notice.id)
            .await?
            .ok_or(Error::Internal)?
            .version,
    );
    let deleted_approver: i64 = client
        .query_one(
            "WITH identity AS (
            INSERT INTO user_identities(kind,email,password_hash,last_tenant_id)
            VALUES('staff','deleted-approver@example.test','not-a-sign-in',$1) RETURNING id
        )
        INSERT INTO users(tenant_id,identity_id,kind,name,deleted_at)
        SELECT $1,id,'staff','Deleted approver',now() FROM identity RETURNING id",
            &[&TENANT],
        )
        .await?
        .get(0);
    client
        .execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed)
         VALUES($1,$2,$3,true)",
            &[
                &TENANT,
                &deleted_approver,
                &bilibi_supply_chain_purchasing::APPROVE_ORDERS,
            ],
        )
        .await?;
    check(
        bilibi_authz::holders(
            client,
            TENANT,
            bilibi_supply_chain_purchasing::APPROVE_ORDERS,
            500,
        )
        .await?
        .contains(&deleted_approver),
        "the deleted approver still appears among capability holders",
    )?;
    // Withhold approval and receiving from the live staff for this
    // submission. The stale grant remains so the notice must commit with an
    // empty recipient list.
    let told = vec![
        bilibi_supply_chain_purchasing::APPROVE_ORDERS.to_owned(),
        bilibi_supply_chain_purchasing::RECEIVE_ORDERS.to_owned(),
    ];
    let denied = client
        .query(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed)
         SELECT u.tenant_id,u.id,c,false FROM users u CROSS JOIN unnest($2::text[]) c
         WHERE u.tenant_id=$1 AND u.kind='staff' AND u.deleted_at IS NULL
         ON CONFLICT DO NOTHING RETURNING user_id,capability",
            &[&TENANT, &told],
        )
        .await?;
    let denied_users: Vec<i64> = denied.iter().map(|row| row.get(0)).collect();
    let denied_keys: Vec<String> = denied.iter().map(|row| row.get(1)).collect();
    let Outcome::Saved(submitted) = purchasing
        .portal_submit_notice(db, portal_a, notice.id, &edits)
        .await?
    else {
        return Err(Error::Internal);
    };
    check(
        submitted.status == DeliveryStatus::Submitted
            && submitted.expected_on == edits.expected_on
            && client
                .query_opt(
                    "SELECT id FROM notifications WHERE tenant_id=$1 AND title=$2 LIMIT 1",
                    &[
                        &TENANT,
                        &format!("Delivery notice {} was submitted.", submitted.notice_number),
                    ],
                )
                .await?
                .is_none(),
        "the delivery notice commits when nobody live may approve or receive",
    )?;
    client
        .execute(
            "DELETE FROM principal_capabilities p USING unnest($2::bigint[],$3::text[]) d(user_id,capability)
         WHERE p.tenant_id=$1 AND p.user_id=d.user_id AND p.capability=d.capability
           AND NOT p.is_allowed",
            &[&TENANT, &denied_users, &denied_keys],
        )
        .await?;
    let submitted_pdfs: i64 = client
        .query_one(
            "SELECT count(*) FROM (supply_chain_purchasing_delivery_notices notice
         CROSS JOIN LATERAL jsonb_each_text(notice.documents) slot)
         JOIN base_media_attachments attachment
           ON attachment.tenant_id=notice.tenant_id AND attachment.public_id=slot.value
         WHERE notice.tenant_id=$1 AND notice.id=$2
           AND attachment.state='submitted' AND attachment.submitted_at IS NOT NULL",
            &[&TENANT, &notice.id],
        )
        .await?
        .get(0);
    check(
        submitted_pdfs == 4,
        "submission keeps all four selected PDFs as submitted evidence",
    )?;
    for kind in DeliveryDocumentKind::ALL {
        let name = if kind == DeliveryDocumentKind::PackingList {
            "replacement"
        } else {
            kind.as_str()
        };
        let expected = pdf(name);
        let supplier_file = purchasing
            .portal_open_notice_document(db, portal_a, notice.id, kind)
            .await?;
        let staff_file = purchasing
            .open_notice_document(db, manager, COMPANY, notice.id, kind)
            .await?;
        let mut supplier_bytes = Vec::new();
        supplier_file
            .into_reader()
            .read_to_end(&mut supplier_bytes)
            .await
            .map_err(|_| Error::Internal)?;
        let mut staff_bytes = Vec::new();
        staff_file
            .into_reader()
            .read_to_end(&mut staff_bytes)
            .await
            .map_err(|_| Error::Internal)?;
        check(
            supplier_bytes == expected.bytes && staff_bytes == expected.bytes,
            &format!("supplier and staff downloaded the saved {}", kind.as_str()),
        )?;
        check(
            matches!(
                purchasing
                    .portal_open_notice_document(db, portal_b, notice.id, kind)
                    .await,
                Err(Error::NotFound)
            ),
            &format!(
                "the same notice and slot reveal no {} to supplier B",
                kind.as_str()
            ),
        )?;
    }
    check(
        purchasing
            .portal_supplier_notice(db, portal_b, notice.id)
            .await?
            .is_none(),
        "supplier B receives no document metadata after submission",
    )?;
    check(
        matches!(
            purchasing
                .portal_upload_notice_document(
                    db,
                    portal_a,
                    notice.id,
                    DeliveryDocumentKind::DeliveryNote,
                    pdf("after-submit"),
                )
                .await?,
            Outcome::Refused(_)
        ),
        "the submitted notice rejects a document replacement",
    )?;
    client
        .execute(
            "UPDATE users SET deleted_at=now() WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &portal_a.scope().user()],
        )
        .await?;
    let stale_open = purchasing
        .portal_open_notice_document(db, portal_a, notice.id, DeliveryDocumentKind::DeliveryNote)
        .await;
    let stale_upload = purchasing
        .portal_upload_notice_document(
            db,
            portal_a,
            notice.id,
            DeliveryDocumentKind::DeliveryNote,
            pdf("stale"),
        )
        .await;
    let stale_read = purchasing
        .portal_supplier_notice(db, portal_a, notice.id)
        .await;
    client
        .execute(
            "UPDATE users SET deleted_at=NULL WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &portal_a.scope().user()],
        )
        .await?;
    check(
        stale_open.is_err() && stale_upload.is_err() && stale_read.is_err(),
        "a deactivated supplier cannot read, upload or download with a stale portal scope",
    )?;
    println!(
        "portal proof: submitted delivery notice record {}",
        notice.id
    );

    Ok(())
}

pub(super) fn pdf(name: &str) -> bilibi_media::Upload {
    bilibi_media::Upload {
        filename: format!("{name}.pdf"),
        bytes: format!("%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\n% {name}\n%%EOF\n").into_bytes(),
    }
}
