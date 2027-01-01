//! Private Base Media attachments selected by document kind on one notice.
use crate::delivery::{
    notice_from_row, notice_json, transition_refusal, LockedNotice, NOTICE_SELECT,
};
use crate::{DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, Outcome, Purchasing};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_media::{
    AttachmentSubject, FileStream, Rules, Subject, SubjectAction, SubjectOwner, Upload,
};
use bilibi_module_registry::Contribution;
use bilibi_tenancy::{AccountKind, PortalScope, ProofClient, ProofFuture, Scope};

const SUBJECT: &str = "supply_chain.delivery_notice";

inventory::submit! {
    Contribution::new(bilibi_media::SUBJECTS, SUBJECT, bilibi_module_registry::Provenance { module: crate::MODULE, source: file!(), line: line!() },
        &Subject { owner: &NoticeMedia })
}

struct NoticeMedia;

impl SubjectOwner for NoticeMedia {
    fn authorize<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        action: SubjectAction,
        subject_id: &'a str,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            let id = subject_id.parse().map_err(|_| Error::NotFound)?;
            let read = matches!(action, SubjectAction::Download | SubjectAction::Inspect);
            if scope.actor().kind() == AccountKind::Staff {
                if !read {
                    return Err(Error::Forbidden);
                }
                let row = client.query_opt(
                    "SELECT company_id,status FROM supply_chain_purchasing_delivery_notices WHERE tenant_id=$1 AND id=$2",
                    &[&scope.tenant(), &id],
                ).await?.ok_or(Error::NotFound)?;
                let company: i64 = row.get(0);
                let status: String = row.get(1);
                // Purchasing view reads every notice's papers. The receive
                // capability reads them only to check goods against them:
                // while the notice awaits goods or is received, never a
                // draft, rejected or cancelled one.
                return match bilibi_company::authorize_work_target(
                    client,
                    scope,
                    company,
                    crate::VIEW,
                )
                .await
                {
                    Err(Error::Forbidden)
                        if matches!(status.as_str(), "submitted" | "accepted" | "received") =>
                    {
                        bilibi_company::authorize_work_target(
                            client,
                            scope,
                            company,
                            crate::RECEIVE_ORDERS,
                        )
                        .await
                        .map(|_| ())
                    }
                    other => other.map(|_| ()),
                };
            }
            let portal = PortalScope::seal(scope.clone())?;
            let cap = if read {
                crate::contributions::PORTAL_SUPPLIER_VIEW
            } else {
                crate::contributions::PORTAL_SUPPLIER_MANAGE
            };
            bilibi_authz::authorize_proof(client, portal.scope(), cap).await?;
            let (_, _, status) = supplier_binding(client, &portal, id).await?;
            match action {
                SubjectAction::Download | SubjectAction::Inspect => Ok(()),
                // A paper may follow until every item on the notice has arrived.
                SubjectAction::Upload | SubjectAction::Retain
                    if status == DeliveryStatus::Draft || status.awaits_goods() =>
                {
                    Ok(())
                }
                SubjectAction::Submit if status.awaits_goods() => Ok(()),
                _ => Err(Error::Forbidden),
            }
        })
    }
}

/// Resolves the supplier and company together, including the portal rule that
/// the organisation may not also be a forwarder.
pub(crate) async fn supplier_binding(
    client: &dyn ProofClient,
    portal: &PortalScope,
    notice_id: i64,
) -> Result<(i64, i64, DeliveryStatus)> {
    let organisation = portal.organisation().ok_or(Error::Forbidden)?.get();
    let row = client.query_opt(
        "SELECT n.company_id,n.supplier_id,n.status
         FROM supply_chain_purchasing_delivery_notices n
         JOIN supply_chain_purchasing_suppliers s
           ON s.tenant_id=n.tenant_id AND s.company_id=n.company_id AND s.id=n.supplier_id
         WHERE n.tenant_id=$1 AND n.id=$2 AND s.party_kind='company' AND s.party_id=$3
           AND NOT EXISTS (SELECT 1 FROM supply_chain_purchasing_forwarders f
                           WHERE f.tenant_id=n.tenant_id AND f.party_kind='company' AND f.party_id=$3)",
        &[&portal.scope().tenant(), &notice_id, &organisation],
    ).await?.ok_or(Error::NotFound)?;
    let status = DeliveryStatus::parse(row.get(2)).ok_or(Error::Internal)?;
    Ok((row.get(0), row.get(1), status))
}

fn subject(id: &str) -> AttachmentSubject<'_> {
    AttachmentSubject { kind: SUBJECT, id }
}

fn media_error(error: bilibi_media::Error) -> Error {
    use bilibi_media::Error as MediaError;
    match error {
        MediaError::Database(error) => error,
        MediaError::NotFound | MediaError::StorageUnavailable | MediaError::Purged => {
            Error::NotFound
        }
        MediaError::Busy => Error::Busy,
        MediaError::TooManyDrafts => {
            Error::refused("Too many pending uploads. Try again after the pending uploads expire.")
        }
        MediaError::ScanningRequired => {
            Error::refused("File scanning is unavailable. Try the upload again later.")
        }
        MediaError::DisallowedType => Error::refused("Choose a PDF file."),
        MediaError::InvalidSize => Error::refused("The file is empty or larger than allowed."),
        MediaError::ScanPending => Error::refused("The file is still being checked."),
        MediaError::Quarantined | MediaError::ScanFailed | MediaError::NotScanned => {
            Error::refused("The file is unavailable after a security check.")
        }
        error => {
            bilibi_module_registry::server_log!(Error, "Delivery notice media: {error}");
            Error::Internal
        }
    }
}

impl Purchasing {
    /// Upload one PDF for the signed-in supplier: to any slot of a draft
    /// notice, or to an empty slot of a submitted or accepted one, where it
    /// is kept as submitted evidence at once.
    pub async fn portal_upload_notice_document(
        &self,
        db: &mut Db,
        portal: &PortalScope,
        notice_id: i64,
        kind: DeliveryDocumentKind,
        file: Upload,
    ) -> Result<Outcome<DeliveryNotice>> {
        let live = {
            let client = db.get().await?;
            let live = crate::delivery_portal::reprove(
                self,
                &**client,
                portal,
                crate::contributions::PORTAL_SUPPLIER_MANAGE,
            )
            .await?;
            let (_, _, status) = supplier_binding(&**client, &live, notice_id).await?;
            if status != DeliveryStatus::Draft && !status.awaits_goods() {
                return Ok(Outcome::Refused(transition_refusal(status, "edited")));
            }
            // Once submitted, only an empty slot takes a paper: decide that
            // before Media stores the bytes.
            if status.awaits_goods()
                && client
                    .query_one(
                        "SELECT jsonb_exists(documents,$3) \
                         FROM supply_chain_purchasing_delivery_notices \
                         WHERE tenant_id=$1 AND id=$2",
                        &[&live.scope().tenant(), &notice_id, &kind.as_str()],
                    )
                    .await?
                    .get(0)
            {
                return Ok(Outcome::Refused(transition_refusal(status, "edited")));
            }
            live
        };
        let id = notice_id.to_string();
        let attachment = self
            .media
            .upload_attachment(
                db,
                live.scope(),
                subject(&id),
                file,
                Rules {
                    max_bytes: Some(bilibi_ui::upload::MAX_FILE_SIZE),
                    allowed_mime_types: Some(vec!["application/pdf".into()]),
                },
            )
            .await
            .map_err(media_error)?;

        // Media collects unbound drafts. The audited write retains the attachment
        // atomically with the slot, including when the commit result is uncertain.
        crate::delivery_portal::supplier_notice_write(
            self,
            db,
            &live,
            notice_id,
            crate::delivery_portal::NoticeAction::Document(kind, &attachment.public_id),
        )
        .await
    }

    /// Opens a notice document for staff with view access to the buying
    /// company, or with [`crate::RECEIVE_ORDERS`] there while the notice
    /// awaits goods or is received.
    pub async fn open_notice_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        notice_id: i64,
        kind: DeliveryDocumentKind,
    ) -> Result<FileStream> {
        let notice = match self
            .get_delivery_notice(db, scope, company, notice_id)
            .await
        {
            Err(Error::Forbidden) => self
                .delivery_notice_in_tenant(db, scope, notice_id)
                .await?
                .filter(|notice| notice.company_id == company && notice.papers_for_receiving()),
            other => other?,
        }
        .ok_or(Error::NotFound)?;
        self.open_document(db, scope, &notice, kind).await
    }

    /// Opens a document of the supplier whose company is sealed into the portal scope.
    pub async fn portal_open_notice_document(
        &self,
        db: &mut Db,
        portal: &PortalScope,
        notice_id: i64,
        kind: DeliveryDocumentKind,
    ) -> Result<FileStream> {
        let (live, notice) = {
            let client = db.get().await?;
            let live = crate::delivery_portal::reprove(
                self,
                &**client,
                portal,
                crate::contributions::PORTAL_SUPPLIER_VIEW,
            )
            .await?;
            let party = crate::delivery_portal::supplier(&**client, &live).await?;
            let notice =
                crate::delivery_portal::supplier_notice(&**client, &live, &party, notice_id)
                    .await?
                    .ok_or(Error::NotFound)?;
            (live, notice)
        };
        self.open_document(db, live.scope(), &notice, kind).await
    }

    async fn open_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        notice: &DeliveryNotice,
        kind: DeliveryDocumentKind,
    ) -> Result<FileStream> {
        let attachment = notice.documents.get(&kind).ok_or(Error::NotFound)?;
        self.media
            .open_attachment(db, scope, attachment)
            .await
            .map_err(media_error)
    }
}

/// Submit the selected attachments in the same transaction as the notice.
pub(crate) async fn submit_documents(
    facade: &Purchasing,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice: &DeliveryNotice,
) -> Result<Option<crate::Refusal>> {
    let id = notice.id.to_string();
    let attachments: Vec<&str> = notice.documents.values().map(String::as_str).collect();
    match facade
        .media
        .submit_attachments(tx, scope, subject(&id), &attachments)
        .await
    {
        Ok(_) => Ok(None),
        Err(bilibi_media::Error::Quarantined) => {
            Ok(Some(crate::Refusal::DeliveryDocumentQuarantined))
        }
        Err(error) => Err(media_error(error)),
    }
}

/// Replaces one retained attachment in the same audited write as the slot.
///
/// Retention keeps selected files through draft cleanup until notice submission.
pub(crate) async fn set_document(
    facade: &Purchasing,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    notice_id: i64,
    locked: &LockedNotice,
    kind: DeliveryDocumentKind,
    attachment: &str,
) -> Result<Outcome<DeliveryNotice>> {
    let company = locked.company_id;
    let tenant = scope.tenant();
    let id = notice_id.to_string();
    let before = tx
        .sql()
        .query_one(
            &format!("{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"),
            &[&tenant, &company, &notice_id],
        )
        .await?;
    let before = notice_from_row(&before)?;
    if !before.takes_document(kind) {
        return Ok(Outcome::Refused(transition_refusal(
            locked.status,
            "edited",
        )));
    }
    if locked.status == DeliveryStatus::Draft {
        facade
            .media
            .retain_drafts(tx, scope, subject(&id), &[attachment])
            .await
            .map_err(media_error)?;
        if let Some(previous) = before.documents.get(&kind) {
            facade
                .media
                .release_drafts(tx, scope, subject(&id), &[previous])
                .await
                .map_err(media_error)?;
        }
    } else {
        // The notice is already submitted, so the paper that follows it is
        // submitted evidence from the start and is not replaced afterwards.
        match facade
            .media
            .submit_attachments(tx, scope, subject(&id), &[attachment])
            .await
        {
            Ok(_) => {}
            Err(bilibi_media::Error::Quarantined) => {
                return Ok(Outcome::Refused(
                    crate::Refusal::DeliveryDocumentQuarantined,
                ));
            }
            Err(error) => return Err(media_error(error)),
        }
    }

    let key = kind.as_str();
    let attachment = attachment.to_owned();
    tx.mutate(move |sql| {
        Box::pin(async move {
            sql.execute(
                "UPDATE supply_chain_purchasing_delivery_notices
             SET documents=jsonb_set(documents,ARRAY[$4::text],to_jsonb($5::text)),
                 version=version+1,updated_at=now() AT TIME ZONE 'UTC'
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3
               AND status IN ('draft','submitted','accepted')",
                &[&tenant, &company, &notice_id, &key, &attachment],
            )
            .await?;
            let row = sql
                .query_one(
                    &format!(
                        "{NOTICE_SELECT} WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.id=$3"
                    ),
                    &[&tenant, &company, &notice_id],
                )
                .await?;
            let after = notice_from_row(&row)?;
            Ok((
                (),
                vec![Change {
                    kind: "supply_chain.purchasing.delivery_notice".into(),
                    id: notice_id,
                    old: notice_json(&before),
                    new: notice_json(&after),
                }],
            ))
        })
    })
    .await?;

    Ok(Outcome::Saved(
        crate::delivery::get_notice(tx.sql(), scope, company, notice_id)
            .await?
            .ok_or(Error::Internal)?,
    ))
}
