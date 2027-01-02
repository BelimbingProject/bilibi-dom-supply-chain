//! Private Base Media attachments bound to goods receipts.
use crate::{Receipt, ReceiptFile, ReceiptStatus, MANAGE_RECEIPTS, VIEW};
use bilibi_agent_api::plans::PlanAuthority;
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_media::{
    AttachmentBatchError, AttachmentCheck, AttachmentSubject, Media, Rules, Subject, SubjectAction,
    SubjectOwner, UploadRef,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::{AccountKind, ProofClient, ProofFuture, Scope};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use tokio_postgres::GenericClient;
use uuid::Uuid;

pub const MEDIA_SUBJECT: &str = "supply_chain.goods_receipt";
pub const MAX_FILES: usize = bilibi_agent_api::MAX_CONTRACT_FILES;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StagedBatch {
    pub subject_id: String,
    pub files: Vec<ReceiptFile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileReadState {
    Readable,
    Pending,
    Unavailable,
}

struct ReceiptMedia;
static RECEIPT_MEDIA: ReceiptMedia = ReceiptMedia;

inventory::submit! {
    Contribution::new(
        bilibi_media::SUBJECTS,
        MEDIA_SUBJECT,
        Provenance {
            module: crate::MODULE,
            source: file!(),
            line: line!(),
        },
        &Subject {
            owner: &RECEIPT_MEDIA,
        },
    )
}

enum StagingSubject {
    Preview(i64),
    Plan { company_id: i64, user_id: i64 },
}

fn parse_staging_subject(subject_id: &str) -> Option<StagingSubject> {
    let rest = subject_id.strip_prefix("new:")?;
    if let Ok(company_id) = rest.parse::<i64>() {
        return (company_id > 0).then_some(StagingSubject::Preview(company_id));
    }
    let mut parts = rest.splitn(3, ':');
    let company_id = parts.next()?.parse::<i64>().ok().filter(|n| *n > 0)?;
    let user_id = parts.next()?.parse::<i64>().ok().filter(|n| *n > 0)?;
    Uuid::parse_str(parts.next()?).ok()?;
    Some(StagingSubject::Plan {
        company_id,
        user_id,
    })
}

pub(crate) fn preview_staging_subject(company_id: i64) -> String {
    format!("new:{company_id}")
}

pub(crate) fn new_staging_subject(company_id: i64, user_id: i64) -> String {
    format!("new:{company_id}:{user_id}:{}", Uuid::new_v4())
}

impl SubjectOwner for ReceiptMedia {
    fn authorize<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        action: SubjectAction,
        subject_id: &'a str,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if scope.actor().kind() != AccountKind::Staff {
                return Err(Error::Forbidden);
            }
            if let Some(staging) = parse_staging_subject(subject_id) {
                match staging {
                    StagingSubject::Preview(company_id) if action == SubjectAction::Upload => {
                        bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                            .await?;
                        bilibi_company::authorize_work_target(
                            client,
                            scope,
                            company_id,
                            MANAGE_RECEIPTS,
                        )
                        .await?;
                        return Ok(());
                    }
                    StagingSubject::Plan {
                        company_id,
                        user_id,
                    } if user_id == scope.user()
                        && matches!(
                            action,
                            SubjectAction::Upload
                                | SubjectAction::Submit
                                | SubjectAction::Retain
                                | SubjectAction::Discard
                                | SubjectAction::Inspect
                        ) =>
                    {
                        bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                            .await?;
                        bilibi_company::authorize_work_target(
                            client,
                            scope,
                            company_id,
                            MANAGE_RECEIPTS,
                        )
                        .await?;
                        return Ok(());
                    }
                    _ => return Err(Error::Forbidden),
                }
            }
            let receipt_id = subject_id
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Error::NotFound)?;
            let row = client
                .query_opt(
                    "SELECT company_id, status FROM supply_chain_receiving_receipts \
                     WHERE tenant_id=$1 AND id=$2 AND company_id > 0",
                    &[&scope.tenant(), &receipt_id],
                )
                .await?
                .ok_or(Error::NotFound)?;
            let company_id: i64 = row.get(0);
            let status: &str = row.get(1);
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW).await?;
            match action {
                SubjectAction::Download | SubjectAction::Inspect => Ok(()),
                SubjectAction::Upload
                | SubjectAction::Submit
                | SubjectAction::Retain
                | SubjectAction::Discard => {
                    bilibi_company::authorize_work_target(
                        client,
                        scope,
                        company_id,
                        MANAGE_RECEIPTS,
                    )
                    .await?;
                    if status == ReceiptStatus::Draft.as_str() {
                        Ok(())
                    } else {
                        Err(Error::Forbidden)
                    }
                }
            }
        })
    }

    fn authorize_attachment<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        action: SubjectAction,
        subject_id: &'a str,
        attachment_public_id: &'a str,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if !matches!(action, SubjectAction::Download | SubjectAction::Inspect) {
                return self.authorize(client, scope, action, subject_id).await;
            }
            if scope.actor().kind() != AccountKind::Staff {
                return Err(Error::Forbidden);
            }
            if let Some(row) = client
                .query_opt(
                    "SELECT company_id FROM supply_chain_receiving_receipt_attachments \
                     WHERE tenant_id=$1 AND public_id=$2",
                    &[&scope.tenant(), &attachment_public_id],
                )
                .await?
            {
                let company_id: i64 = row.get(0);
                bilibi_company::authorize_work_target(client, scope, company_id, VIEW).await?;
                return Ok(());
            }
            self.authorize(client, scope, action, subject_id).await
        })
    }

    fn authorize_attachments<'a>(
        &'a self,
        client: &'a dyn bilibi_tenancy::ReadClient,
        scope: &'a Scope,
        action: SubjectAction,
        attachments: &'a [AttachmentCheck<'a>],
    ) -> ProofFuture<'a, Vec<bilibi_media::Result<()>>> {
        Box::pin(async move {
            if !matches!(action, SubjectAction::Download | SubjectAction::Inspect) {
                let mut results = Vec::with_capacity(attachments.len());
                for attachment in attachments {
                    results.push(
                        self.authorize(client, scope, action, attachment.subject_id)
                            .await
                            .map_err(bilibi_media::Error::from),
                    );
                }
                return Ok(results);
            }
            if scope.actor().kind() != AccountKind::Staff {
                return Ok((0..attachments.len())
                    .map(|_| Err(bilibi_media::Error::from(Error::Forbidden)))
                    .collect());
            }
            let public_ids: Vec<&str> = attachments
                .iter()
                .map(|attachment| attachment.public_id)
                .collect();
            let rows = match client
                .query(
                    "SELECT public_id, company_id FROM supply_chain_receiving_receipt_attachments \
                     WHERE tenant_id=$1 AND public_id=ANY($2)",
                    &[&scope.tenant(), &public_ids],
                )
                .await
            {
                Ok(rows) => rows,
                Err(_) => {
                    let mut results = Vec::with_capacity(attachments.len());
                    for attachment in attachments {
                        results.push(
                            self.authorize_attachment(
                                client,
                                scope,
                                action,
                                attachment.subject_id,
                                attachment.public_id,
                            )
                            .await
                            .map_err(bilibi_media::Error::from),
                        );
                    }
                    return Ok(results);
                }
            };
            let mut found: HashMap<String, i64> = HashMap::with_capacity(rows.len());
            for row in rows {
                found.insert(row.get(0), row.get(1));
            }
            let mut results = Vec::with_capacity(attachments.len());
            let mut allowed_companies: HashSet<i64> = HashSet::new();
            let mut allowed_subjects: HashSet<&str> = HashSet::new();
            for attachment in attachments {
                if let Some(&company_id) = found.get(attachment.public_id) {
                    if !allowed_companies.contains(&company_id) {
                        match bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
                            .await
                        {
                            Ok(_) => {
                                allowed_companies.insert(company_id);
                            }
                            Err(error) => {
                                results.push(Err(bilibi_media::Error::from(error)));
                                continue;
                            }
                        }
                    }
                    results.push(Ok(()));
                } else if allowed_subjects.contains(attachment.subject_id) {
                    results.push(Ok(()));
                } else {
                    match self
                        .authorize(client, scope, action, attachment.subject_id)
                        .await
                    {
                        Ok(()) => {
                            allowed_subjects.insert(attachment.subject_id);
                            results.push(Ok(()));
                        }
                        Err(error) => results.push(Err(bilibi_media::Error::from(error))),
                    }
                }
            }
            Ok(results)
        })
    }
}

pub(crate) fn map_batch_error(err: AttachmentBatchError) -> bilibi_agent_api::Error {
    match err {
        AttachmentBatchError::File {
            index,
            filename,
            error,
        } => bilibi_agent_api::invalid(&format!("files.{index}"), format!("{filename}: {error}")),
        AttachmentBatchError::Batch(bilibi_media::Error::Database(Error::Forbidden)) => {
            bilibi_agent_api::Error::Forbidden
        }
        AttachmentBatchError::Batch(bilibi_media::Error::Database(Error::NotFound))
        | AttachmentBatchError::Batch(bilibi_media::Error::NotFound) => {
            bilibi_agent_api::Error::NotFound
        }
        AttachmentBatchError::Batch(other) => bilibi_agent_api::invalid("files", other.to_string()),
    }
}

pub(crate) fn map_media_db_error(err: bilibi_media::Error) -> Error {
    match err {
        bilibi_media::Error::NotFound => Error::NotFound,
        bilibi_media::Error::Database(db_err) => db_err,
        bilibi_media::Error::Quarantined => {
            Error::refused("One of the chosen files did not pass the security check.")
        }
        other => Error::refused(other.to_string()),
    }
}

pub(crate) async fn inspect_contract_files(
    media: &Media,
    db: &mut Db,
    scope: &Scope,
    subject_id: &str,
    files: &[UploadRef<'_>],
) -> std::result::Result<(), bilibi_agent_api::Error> {
    if files.is_empty() {
        return Ok(());
    }
    if files.len() > MAX_FILES {
        return Err(bilibi_agent_api::invalid(
            "files",
            format!("must contain at most {MAX_FILES} files"),
        ));
    }
    media
        .inspect_attachments(
            db,
            scope,
            AttachmentSubject {
                kind: MEDIA_SUBJECT,
                id: subject_id,
            },
            files,
            &Rules::default(),
        )
        .await
        .map(|_| ())
        .map_err(map_batch_error)
}

pub(crate) async fn stage_contract_files(
    media: &Media,
    db: &mut Db,
    scope: &Scope,
    authority: &dyn PlanAuthority,
    subject_id: String,
    files: &[UploadRef<'_>],
) -> std::result::Result<Option<StagedBatch>, bilibi_agent_api::Error> {
    if files.is_empty() {
        return Ok(None);
    }
    if files.len() > MAX_FILES {
        return Err(bilibi_agent_api::invalid(
            "files",
            format!("must contain at most {MAX_FILES} files"),
        ));
    }
    let uploaded = media
        .upload_attachments_for_plan(
            db,
            scope,
            authority,
            AttachmentSubject {
                kind: MEDIA_SUBJECT,
                id: &subject_id,
            },
            files,
            &Rules::default(),
        )
        .await
        .map_err(map_batch_error)?;
    let staged = uploaded
        .into_iter()
        .zip(files.iter())
        .map(|(att, raw)| ReceiptFile {
            public_id: att.public_id,
            name: att
                .original_filename
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| raw.filename.trim().to_owned()),
        })
        .collect();
    Ok(Some(StagedBatch {
        subject_id,
        files: staged,
    }))
}

pub(crate) async fn list_for_receipt(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    receipt_id: i64,
) -> Result<Vec<ReceiptFile>> {
    Ok(client
        .query(
            "SELECT public_id, name FROM supply_chain_receiving_receipt_attachments \
             WHERE tenant_id=$1 AND receipt_id=$2 ORDER BY id ASC",
            &[&tenant, &receipt_id],
        )
        .await?
        .into_iter()
        .map(|row| ReceiptFile {
            public_id: row.get(0),
            name: row.get(1),
        })
        .collect())
}

pub(crate) async fn attach_files(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    receipts: &mut [Receipt],
) -> Result<()> {
    let ids: Vec<i64> = receipts.iter().map(|r| r.id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows = client
        .query(
            "SELECT receipt_id, public_id, name \
             FROM supply_chain_receiving_receipt_attachments \
             WHERE tenant_id=$1 AND company_id=$2 AND receipt_id = ANY($3) \
             ORDER BY receipt_id, id ASC",
            &[&tenant, &company, &ids],
        )
        .await?;
    let mut by_id: HashMap<i64, Vec<ReceiptFile>> = HashMap::new();
    for row in rows {
        let receipt_id: i64 = row.get(0);
        by_id.entry(receipt_id).or_default().push(ReceiptFile {
            public_id: row.get(1),
            name: row.get(2),
        });
    }
    for receipt in receipts {
        if let Some(files) = by_id.remove(&receipt.id) {
            receipt.files = files;
        }
    }
    Ok(())
}

pub(crate) async fn bind_staged_in(
    media: &Media,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    receipt_id: i64,
    staged: &StagedBatch,
) -> Result<Vec<ReceiptFile>> {
    if staged.files.is_empty() {
        return list_for_receipt(tx.sql(), scope.tenant(), receipt_id).await;
    }
    let tenant = scope.tenant();
    let existing = list_for_receipt(tx.sql(), tenant, receipt_id).await?;
    let new_files: Vec<ReceiptFile> = staged
        .files
        .iter()
        .filter(|f| !existing.iter().any(|e| e.public_id == f.public_id))
        .cloned()
        .collect();
    if existing.len().saturating_add(new_files.len()) > MAX_FILES {
        return Err(Error::refused(format!(
            "A goods receipt can have at most {MAX_FILES} attachments."
        )));
    }
    let public_ids: Vec<&str> = staged.files.iter().map(|f| f.public_id.as_str()).collect();
    media
        .submit_attachments(
            tx,
            scope,
            AttachmentSubject {
                kind: MEDIA_SUBJECT,
                id: &staged.subject_id,
            },
            &public_ids,
        )
        .await
        .map_err(map_media_db_error)?;
    if new_files.is_empty() {
        return Ok(existing);
    }
    let to_insert = new_files.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::with_capacity(to_insert.len());
            for file in to_insert {
                let row = sql
                    .query_one(
                        "INSERT INTO supply_chain_receiving_receipt_attachments(\
                            tenant_id, company_id, receipt_id, public_id, name\
                         ) VALUES($1, $2, $3, $4, $5) RETURNING id",
                        &[
                            &tenant,
                            &company_id,
                            &receipt_id,
                            &file.public_id,
                            &file.name,
                        ],
                    )
                    .await?;
                changes.push(Change {
                    kind: "supply_chain.receiving.receipt_attachment".into(),
                    id: row.get(0),
                    old: json!({}),
                    new: json!({
                        "receipt_id": receipt_id,
                        "public_id": file.public_id,
                        "name": file.name,
                    }),
                });
            }
            Ok(((), changes))
        })
    })
    .await?;
    list_for_receipt(tx.sql(), tenant, receipt_id).await
}

pub(crate) async fn read_states(
    media: &Media,
    db: &Db,
    scope: &Scope,
    files: &[ReceiptFile],
) -> Result<HashMap<String, FileReadState>> {
    let mut out = HashMap::with_capacity(files.len());
    if files.is_empty() {
        return Ok(out);
    }
    let client = db.get().await?;
    let public_ids: Vec<&str> = files.iter().map(|file| file.public_id.as_str()).collect();
    let inspected = media
        .inspect_readable_attachments(&**client, scope, &public_ids)
        .await;
    for (file, result) in files.iter().zip(inspected) {
        let state = match result {
            Ok(_) => FileReadState::Readable,
            Err(bilibi_media::Error::ScanPending) => FileReadState::Pending,
            Err(
                bilibi_media::Error::Quarantined
                | bilibi_media::Error::ScanFailed
                | bilibi_media::Error::NotScanned
                | bilibi_media::Error::NotFound
                | bilibi_media::Error::Purged
                | bilibi_media::Error::Database(Error::NotFound | Error::Forbidden),
            ) => FileReadState::Unavailable,
            Err(bilibi_media::Error::Database(error)) => return Err(error),
            Err(_) => FileReadState::Unavailable,
        };
        out.insert(file.public_id.clone(), state);
    }
    Ok(out)
}
