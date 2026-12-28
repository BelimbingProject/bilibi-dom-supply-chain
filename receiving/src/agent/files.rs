//! File-staging goods-receipt write handlers (`create` and `attach_files`)
//! supporting live-page uploads and inline base64 files from AI Connect.
use super::service;
use super::support::{db, id, review_record};
use super::writes::{files_json, new_receipt, receipt_record};
use crate::files::{self, StagedBatch, MAX_FILES};
use crate::{lifecycle, records, ReceiptStatus, Refusal, MANAGE_RECEIPTS};
use bilibi_agent_api::{
    decode_inline_files, has_inline_files, inline_files_len, inline_files_schema, json::Output,
    plans::PlanAuthority, refuse_review_files, ContractFileRef, OperationClient, OperationFuture,
    PrepareFuture, Result, WriteHandler,
};
use bilibi_database::{Db, MutationTransaction};
use bilibi_media::UploadRef;
use bilibi_tenancy::{Channel, Scope};
use serde_json::{json, Value};

pub(crate) const ATTACH_FILES: &str = "supply_chain.receiving.receipt.attach_files";

fn decode_staged(prepared: Option<&Value>) -> Result<Option<StagedBatch>> {
    match prepared {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|_| db(bilibi_database::Error::Internal)),
        _ => Ok(None),
    }
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_RECEIPTS,
        "Save a goods receipt",
        "order_id",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let receipt = new_receipt(input, order_id);
    let service = service()?;
    let prepared = if let Some(tx) = client.transaction() {
        lifecycle::prepare_create(service, tx, scope, company_id, &receipt).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        lifecycle::prepare_create(service, sql, scope, company_id, &receipt).await
    }
    .map_err(db)?;
    if let Err(reason) = prepared {
        return Err(super::support::refusal(scope, reason));
    }
    reviewed["lines"] = json!(input.get("lines").cloned().unwrap_or(json!([])));
    if let Some(items) = input.get("files").and_then(Value::as_array) {
        if !items.is_empty() {
            reviewed["file_count"] = json!(items.len());
        }
    }
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
    prepared: Option<&Value>,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let order_id = id(input, "order_id")?;
    let receipt = new_receipt(input, order_id);
    let staged = decode_staged(prepared)?;
    let service = service()?;
    if !super::support::open(tx, scope, company_id, MANAGE_RECEIPTS)
        .await
        .map_err(db)?
    {
        return Err(super::support::archived());
    }
    match lifecycle::create(service, tx, scope, company_id, &receipt)
        .await
        .map_err(db)?
    {
        crate::Outcome::Saved(mut saved) => {
            if let Some(batch) = staged.as_ref() {
                saved.files =
                    files::bind_staged_in(&service.media, tx, scope, company_id, saved.id, batch)
                        .await
                        .map_err(db)?;
            }
            Ok(json!({"record": receipt_record(saved)}).into())
        }
        crate::Outcome::Refused(reason) => Err(super::support::refusal(scope, reason)),
        crate::Outcome::CompanyArchived => Err(super::support::archived()),
    }
}

async fn preview_attach_files(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_RECEIPTS,
        "Attach files to a goods receipt",
        "receipt_id",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let receipt_id = id(input, "receipt_id")?;
    let incoming = input
        .get("files")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if scope.channel() != Channel::Web && incoming == 0 {
        return Err(bilibi_agent_api::invalid(
            "files",
            "Choose at least one file to attach.",
        ));
    }
    let receipt = if let Some(tx) = client.transaction() {
        records::get(tx, scope.tenant(), company_id, receipt_id, false)
            .await
            .map_err(db)?
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        records::get(sql, scope.tenant(), company_id, receipt_id, false)
            .await
            .map_err(db)?
    }
    .ok_or_else(|| super::support::refusal(scope, Refusal::ReceiptNotFound))?;
    if receipt.status != ReceiptStatus::Draft {
        return Err(super::support::refusal(
            scope,
            Refusal::InvalidTransition {
                status: receipt.status.as_str(),
                target: "draft",
            },
        ));
    }
    if receipt.files.len().saturating_add(incoming) > MAX_FILES {
        return Err(bilibi_agent_api::invalid(
            "files",
            format!("A goods receipt can have at most {MAX_FILES} attachments."),
        ));
    }
    if incoming > 0 {
        reviewed["file_count"] = json!(incoming);
    }
    Ok(reviewed)
}

async fn commit_attach_files(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
    prepared: Option<&Value>,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let receipt_id = id(input, "receipt_id")?;
    let Some(staged) = decode_staged(prepared)? else {
        return Err(bilibi_agent_api::invalid(
            "files",
            "Choose at least one file to attach.",
        ));
    };
    let service = service()?;
    if !super::support::open(tx, scope, company_id, MANAGE_RECEIPTS)
        .await
        .map_err(db)?
    {
        return Err(super::support::archived());
    }
    let current = records::locked(tx, scope, company_id, receipt_id)
        .await
        .map_err(db)?
        .ok_or_else(|| super::support::refusal(scope, Refusal::ReceiptNotFound))?;
    if current.status != ReceiptStatus::Draft {
        return Err(super::support::refusal(
            scope,
            Refusal::InvalidTransition {
                status: current.status.as_str(),
                target: "draft",
            },
        ));
    }
    let attached =
        files::bind_staged_in(&service.media, tx, scope, company_id, receipt_id, &staged)
            .await
            .map_err(db)?;
    let mut record = receipt_record(current);
    record["files"] = json!(files_json(&attached));
    Ok(json!({"record": record}).into())
}

pub(crate) struct Create;
impl WriteHandler for Create {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn accepts_files(&self) -> bool {
        true
    }
    fn inline_file_len(&self, input: &Value) -> usize {
        inline_files_len(input, "files")
    }
    fn prepares(&self) -> bool {
        true
    }
    fn prepares_input(&self, input: &Value) -> bool {
        has_inline_files(input, "files")
    }
    fn prepares_preview(&self) -> bool {
        true
    }
    fn prepares_preview_input(&self, input: &Value) -> bool {
        has_inline_files(input, "files")
    }
    fn check_review_draft<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        input: &'a Value,
        _review_schema: &'a mut Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move { refuse_review_files(input, "files") })
    }
    fn prepare_preview<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        input: &'a Value,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            let decoded = decode_inline_files(input, "files", MAX_FILES)?;
            let refs: Vec<UploadRef<'_>> = decoded.iter().map(|f| f.as_ref().into()).collect();
            let subject = files::preview_staging_subject(company_id);
            files::inspect_contract_files(&service()?.media, db, scope, &subject, &refs).await?;
            Ok(None)
        })
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move { preview_create(client, scope, input).await.map(Into::into) })
    }
    fn prepare_with_files<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        input: &'a Value,
        authority: &'a dyn PlanAuthority,
        uploaded: &'a [ContractFileRef<'a>],
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            let inline = decode_inline_files(input, "files", MAX_FILES)?;
            let mut all: Vec<UploadRef<'_>> = uploaded.iter().copied().map(Into::into).collect();
            all.extend(inline.iter().map(|f| UploadRef::from(f.as_ref())));
            if all.is_empty() {
                return Ok(None);
            }
            let subject_id = files::new_staging_subject(company_id, scope.user());
            let staged = files::stage_contract_files(
                &service()?.media,
                db,
                scope,
                authority,
                subject_id,
                &all,
            )
            .await?;
            Ok(staged.and_then(|batch| serde_json::to_value(batch).ok()))
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, scope, input, None)
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move { commit_create(tx, scope, input, prepared).await })
    }
}

pub(crate) struct AttachFiles;
impl WriteHandler for AttachFiles {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn accepts_files(&self) -> bool {
        true
    }
    fn inline_file_len(&self, input: &Value) -> usize {
        inline_files_len(input, "files")
    }
    fn prepares(&self) -> bool {
        true
    }
    fn prepares_input(&self, input: &Value) -> bool {
        has_inline_files(input, "files")
    }
    fn prepares_preview(&self) -> bool {
        true
    }
    fn prepares_preview_input(&self, input: &Value) -> bool {
        has_inline_files(input, "files")
    }
    fn check_review_draft<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        input: &'a Value,
        _review_schema: &'a mut Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move { refuse_review_files(input, "files") })
    }
    fn prepare_preview<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        input: &'a Value,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let receipt_id = id(input, "receipt_id")?;
            let decoded = decode_inline_files(input, "files", MAX_FILES)?;
            let refs: Vec<UploadRef<'_>> = decoded.iter().map(|f| f.as_ref().into()).collect();
            let subject = receipt_id.to_string();
            files::inspect_contract_files(&service()?.media, db, scope, &subject, &refs).await?;
            Ok(None)
        })
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_attach_files(client, scope, input)
                .await
                .map(Into::into)
        })
    }
    fn prepare_with_files<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        input: &'a Value,
        authority: &'a dyn PlanAuthority,
        uploaded: &'a [ContractFileRef<'a>],
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let receipt_id = id(input, "receipt_id")?;
            let inline = decode_inline_files(input, "files", MAX_FILES)?;
            let mut all: Vec<UploadRef<'_>> = uploaded.iter().copied().map(Into::into).collect();
            all.extend(inline.iter().map(|f| UploadRef::from(f.as_ref())));
            if all.is_empty() {
                return Ok(None);
            }
            let staged = files::stage_contract_files(
                &service()?.media,
                db,
                scope,
                authority,
                receipt_id.to_string(),
                &all,
            )
            .await?;
            Ok(staged.and_then(|batch| serde_json::to_value(batch).ok()))
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, scope, input, None)
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move { commit_attach_files(tx, scope, input, prepared).await })
    }
}

pub(crate) static CREATE_OP: Create = Create;
pub(crate) static ATTACH_FILES_OP: AttachFiles = AttachFiles;

pub(crate) fn attach_files_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","receipt_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "receipt_id":{"type":"integer","minimum":1},
        "files": inline_files_schema("Photos or files to attach to the draft goods receipt (at most 20 files total on the receipt, 8 MiB total decoded per call).")
    }})
}
