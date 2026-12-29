//! Reviewed purchase-request operations. Pages and AI Connect commit through
//! these handlers on the plan's transaction; request history stays inside
//! the private request writes.
use super::support::{company_write, db, id, review, review_record, sql_refusal};
use crate::agent_handler;
use crate::request_files::{self, StagedBatch, MAX_FILES};
use crate::requests;
use crate::{
    NewRequest, NewRequestLine, RecordFile, Request, RequestLine, RequestStatus, MANAGE_REQUESTS,
};
use bilibi_agent_api::{
    decode_inline_files, has_inline_files, inline_files_len, inline_files_schema, json::Output,
    plans::PlanAuthority, refuse_review_files, ContractFileRef, OperationClient, OperationFuture,
    PrepareFuture, Result, WriteHandler,
};
use bilibi_database::{Db, MutationTransaction};
use bilibi_media::UploadRef;
use bilibi_tenancy::{Channel, Scope};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

pub(crate) const UPDATE: &str = "supply_chain.purchasing.request.update";
pub(crate) const CREATE: &str = "supply_chain.purchasing.request.create";
pub(crate) const ATTACH_FILES: &str = "supply_chain.purchasing.request.attach_files";
pub(crate) const SUBMIT: &str = "supply_chain.purchasing.request.submit";
pub(crate) const CANCEL: &str = "supply_chain.purchasing.request.cancel";

pub(crate) fn revision(request: &Request) -> String {
    // Draft edits keep the Workflow version and can share the same updated_at second.
    let lines = request.lines.iter().map(line_record).collect::<Vec<_>>();
    let facts = json!([
        requests::to_json(request),
        request.submitted_at,
        request.updated_at,
        lines
    ]);
    let digest = Sha256::digest(facts.to_string());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn request_row(request: &Request) -> Value {
    json!({
        "id": request.id,
        "request_number": request.request_number,
        "title": request.title,
        "line_count": request.lines.len(),
        "needed_on": request.needed_on,
        "currency_code": request.currency_code,
        "category": request.category,
        "estimated_total": request.estimated_total().to_string(),
        "version": request.version,
        "approval_request_id": request.approval_request_id,
        "status": request.status.as_str(),
        "decision_reason": request.decision_reason,
        "custom_fields": request.custom_fields,
        "files": files_json(&request.files),
        "revision": revision(request),
    })
}

fn files_json(files: &[RecordFile]) -> Vec<Value> {
    files
        .iter()
        .map(|file| json!({"public_id": file.public_id, "name": file.name}))
        .collect()
}

pub(super) fn request_record(request: Request) -> Value {
    let estimated_total = request.estimated_total();
    json!({
        "id": request.id,
        "request_number": request.request_number,
        "status": request.status.as_str(),
        "revision": revision(&request),
        "version": request.version,
        "approval_request_id": request.approval_request_id,
        "submitted_by_user_id": request.submitted_by_user_id,
        "title": request.title,
        "justification": request.justification,
        "needed_on": request.needed_on,
        "currency_code": request.currency_code,
        "category": request.category,
        "estimated_total": estimated_total.to_string(),
        "custom_fields": request.custom_fields,
        "lines": request.lines.iter().map(line_record).collect::<Vec<_>>(),
        "files": files_json(&request.files),
    })
}

fn line_record(line: &RequestLine) -> Value {
    json!({
        "id": line.id, "line_number": line.line_number, "description": line.description,
        "external_item_ref": line.external_item_ref, "quantity": line.quantity.to_string(),
        "unit": line.unit,
        "estimated_unit_price": line.estimated_unit_price.map(|p| p.to_string()),
    })
}

fn lines(input: &Value) -> Vec<NewRequestLine> {
    input["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| NewRequestLine {
            description: bilibi_agent_api::text_field(line, "description"),
            external_item_ref: bilibi_agent_api::text_field(line, "external_item_ref"),
            quantity: bilibi_agent_api::text_field(line, "quantity"),
            unit: bilibi_agent_api::text_field(line, "unit"),
            estimated_unit_price: bilibi_agent_api::text_field(line, "estimated_unit_price"),
        })
        .collect()
}

fn custom_fields(input: &Value) -> Map<String, Value> {
    match &input["custom_fields"] {
        Value::Object(fields) => fields.clone(),
        _ => Map::new(),
    }
}

fn new_request(input: &Value) -> NewRequest {
    NewRequest {
        title: bilibi_agent_api::text_field(input, "title"),
        justification: bilibi_agent_api::text_field(input, "justification"),
        needed_on: bilibi_agent_api::text_field(input, "needed_on"),
        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
        category: bilibi_agent_api::text_field(input, "category"),
        lines: lines(input),
        custom_fields: custom_fields(input),
    }
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Save purchase request",
    )
    .await?;
    let request = new_request(input);
    let prepared = if let Some(tx) = client.transaction() {
        requests::prepare_create(tx, None, scope, &request).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        requests::prepare_create(sql, None, scope, &request).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    reviewed["title"] = json!(bilibi_agent_api::text_field(input, "title"));
    if let Some(items) = input.get("files").and_then(Value::as_array) {
        if !items.is_empty() {
            reviewed["file_count"] = json!(items.len());
        }
    }
    Ok(reviewed)
}

fn decode_staged(prepared: Option<&Value>) -> Result<Option<StagedBatch>> {
    match prepared {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|_| db(bilibi_database::Error::Internal)),
        _ => Ok(None),
    }
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
    prepared: Option<&Value>,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request = new_request(input);
    let staged = decode_staged(prepared)?;
    let media = super::media()?;
    if !super::guard::open(tx, scope, company_id, MANAGE_REQUESTS)
        .await
        .map_err(db)?
    {
        return Err(super::support::archived());
    }
    match requests::create(tx, scope, company_id, &request)
        .await
        .map_err(db)?
    {
        crate::Outcome::Saved(mut saved) => {
            if let Some(batch) = staged.as_ref() {
                saved.files =
                    request_files::bind_staged_in(media, tx, scope, company_id, saved.id, batch)
                        .await
                        .map_err(db)?;
            }
            Ok(json!({"record": request_record(saved)}).into())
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
        MANAGE_REQUESTS,
        "Attach files to purchase request",
        "request_id",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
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
    let request = if let Some(tx) = client.transaction() {
        requests::get(tx, scope, company_id, request_id)
            .await
            .map_err(db)?
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        requests::get(sql, scope, company_id, request_id)
            .await
            .map_err(db)?
    }
    .ok_or_else(|| super::support::refusal(scope, crate::Refusal::RequestNotFound))?;
    if request.status != RequestStatus::Draft {
        return Err(super::support::refusal(
            scope,
            crate::Refusal::InvalidTransition {
                status: request.status.as_str(),
                target: "draft",
            },
        ));
    }
    if request.files.len().saturating_add(incoming) > MAX_FILES {
        return Err(bilibi_agent_api::invalid(
            "files",
            format!("A purchase request can have at most {MAX_FILES} attachments."),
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
    let request_id = id(input, "request_id")?;
    let Some(staged) = decode_staged(prepared)? else {
        return Err(bilibi_agent_api::invalid(
            "files",
            "Choose at least one file to attach.",
        ));
    };
    let media = super::media()?;
    if !super::guard::open(tx, scope, company_id, MANAGE_REQUESTS)
        .await
        .map_err(db)?
    {
        return Err(super::support::archived());
    }
    let current = match requests::locked(tx, scope, company_id, request_id)
        .await
        .map_err(db)?
    {
        Ok(request) => request,
        Err(reason) => return Err(super::support::refusal(scope, reason)),
    };
    if current.status != RequestStatus::Draft {
        return Err(super::support::refusal(
            scope,
            crate::Refusal::InvalidTransition {
                status: current.status.as_str(),
                target: "draft",
            },
        ));
    }
    request_files::bind_staged_in(media, tx, scope, company_id, request_id, &staged)
        .await
        .map_err(db)?;
    let saved = requests::get(tx.sql(), scope, company_id, request_id)
        .await
        .map_err(db)?
        .ok_or_else(|| db(bilibi_database::Error::Internal))?;
    Ok(json!({"record": request_record(saved)}).into())
}

async fn preview_submit(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Confirm purchase request",
        "request_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let tx = client
        .transaction()
        .ok_or_else(|| db(bilibi_database::Error::Internal))?;
    let prepared = requests::prepare_submit(tx.into(), scope, company, request_id, false)
        .await
        .map_err(db)?;
    let request = sql_refusal(scope, prepared)?;
    let submit_review = crate::request_approval::review_submit(tx, scope, company, &request)
        .await
        .map_err(db)?;
    let submit_review = sql_refusal(scope, submit_review)?;
    if let Some(given) = input.get("expected").and_then(Value::as_str) {
        if given != submit_review.expected {
            return Err(super::support::refusal(scope, crate::Refusal::RuleChanged));
        }
    }
    reviewed["expected"] = json!(submit_review.expected);
    reviewed["requires_approval"] = json!(submit_review.requires_approval);
    reviewed["estimated_total"] = json!(submit_review.estimated_total);
    reviewed["currency_code"] = json!(submit_review.currency_code);
    Ok(reviewed)
}

async fn commit_submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let expected = input
        .get("expected")
        .and_then(Value::as_str)
        .ok_or_else(|| super::support::refusal(scope, crate::Refusal::RuleChanged))?;
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_REQUESTS,
        requests::submit(tx, scope, company_id, request_id, Some(expected)),
        |request| request_row(&request)
    )
}

fn changes(input: &Value) -> crate::RequestChanges {
    crate::RequestChanges {
        title: input
            .get("title")
            .map(|_| bilibi_agent_api::text_field(input, "title")),
        needed_on: input
            .get("needed_on")
            .map(|_| bilibi_agent_api::text_field(input, "needed_on")),
        justification: input
            .get("justification")
            .map(|_| bilibi_agent_api::text_field(input, "justification")),
        category: input
            .get("category")
            .map(|_| bilibi_agent_api::text_field(input, "category")),
        currency_code: input
            .get("currency_code")
            .map(|_| bilibi_agent_api::text_field(input, "currency_code")),
        custom_fields: custom_fields(input),
        lines: input.get("lines").map(|_| lines(input)),
    }
}

async fn edited_record(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    input: &Value,
) -> Result<Request> {
    let company = id(input, "company_id")?;
    let record_id = id(input, "request_id")?;
    let current = requests::get(sql, scope, company, record_id)
        .await
        .map_err(db)?
        .ok_or(bilibi_agent_api::Error::NotFound)?;
    super::support::check_revision(input, &revision(&current))?;
    Ok(current)
}

async fn review_changes(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let current = edited_record(sql, scope, input).await?;
    requests::prepare_update(sql, None, scope, &current, &changes(input))
        .await
        .map_err(db)?
        .map_err(|reason| super::support::refusal(scope, reason))?;
    Ok(request_record(current))
}

async fn preview_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Edit draft purchase request",
        "request_id",
    )
    .await?;
    reviewed["record"] = if let Some(tx) = client.transaction() {
        review_changes(tx, scope, input).await?
    } else {
        review_changes(client.sql_client().await.map_err(db)?, scope, input).await?
    };
    reviewed["changes"] = input.clone();
    Ok(reviewed)
}

async fn commit_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company = id(input, "company_id")?;
    let record_id = id(input, "request_id")?;

    if !super::guard::open(tx, scope, company, MANAGE_REQUESTS)
        .await
        .map_err(db)?
    {
        return Err(super::support::archived());
    }
    edited_record(tx.sql(), scope, input).await?;
    super::support::saved(
        scope,
        requests::update(tx, scope, company, record_id, &changes(input)).await,
        request_record,
    )
}

agent_handler!(RequestUpdate, preview_update, commit_update);
pub(crate) static REQUEST_UPDATE: RequestUpdate = RequestUpdate;

pub(crate) fn update_schema() -> Value {
    let mut schema = create_schema();
    schema["required"] = json!(["company_id", "request_id", "expected_revision"]);
    let properties = schema["properties"]
        .as_object_mut()
        .expect("create properties");
    properties.remove("files");
    properties.insert("request_id".into(), json!({"type":"integer","minimum":1}));
    properties.insert("expected_revision".into(),json!({"type":"string","description":"Copy revision from the purchase request being edited."}));
    schema["properties"]["lines"]["description"] = json!("Include all lines when replacing them.");
    schema["properties"]["custom_fields"]["description"] =
        json!("Include only the custom fields you want to change.");
    schema
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let reviewed = review_record(
        client,
        scope,
        input,
        MANAGE_REQUESTS,
        "Cancel purchase request",
        "request_id",
    )
    .await?;
    let company = id(input, "company_id")?;
    let request = id(input, "request_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    let prepared = if let Some(tx) = client.transaction() {
        requests::prepare_cancel(tx, scope, company, request, &reason, false).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        requests::prepare_cancel(sql, scope, company, request, &reason, false).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    Ok(reviewed)
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let request_id = id(input, "request_id")?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        MANAGE_REQUESTS,
        requests::cancel(tx, scope, company_id, request_id, &reason),
        |request| request_row(&request)
    )
}

pub(crate) struct RequestCreate;
impl WriteHandler for RequestCreate {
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
            let subject = request_files::preview_staging_subject(company_id);
            request_files::inspect_contract_files(super::media()?, db, scope, &subject, &refs)
                .await?;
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
        files: &'a [ContractFileRef<'a>],
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let company_id = id(input, "company_id")?;
            let inline = decode_inline_files(input, "files", MAX_FILES)?;
            let mut all: Vec<UploadRef<'_>> = files.iter().copied().map(Into::into).collect();
            all.extend(inline.iter().map(|f| UploadRef::from(f.as_ref())));
            if all.is_empty() {
                return Ok(None);
            }
            let subject_id = request_files::new_staging_subject(company_id, scope.user());
            let staged = request_files::stage_contract_files(
                super::media()?,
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

pub(crate) struct RequestAttachFiles;
impl WriteHandler for RequestAttachFiles {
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
            let request_id = id(input, "request_id")?;
            let decoded = decode_inline_files(input, "files", MAX_FILES)?;
            let refs: Vec<UploadRef<'_>> = decoded.iter().map(|f| f.as_ref().into()).collect();
            let subject = request_id.to_string();
            request_files::inspect_contract_files(super::media()?, db, scope, &subject, &refs)
                .await?;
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
        files: &'a [ContractFileRef<'a>],
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let request_id = id(input, "request_id")?;
            let inline = decode_inline_files(input, "files", MAX_FILES)?;
            let mut all: Vec<UploadRef<'_>> = files.iter().copied().map(Into::into).collect();
            all.extend(inline.iter().map(|f| UploadRef::from(f.as_ref())));
            if all.is_empty() {
                return Ok(None);
            }
            let staged = request_files::stage_contract_files(
                super::media()?,
                db,
                scope,
                authority,
                request_id.to_string(),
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

agent_handler!(
    RequestSubmit,
    preview_submit,
    commit_submit,
    review_binding = "expected"
);
agent_handler!(RequestCancel, preview_cancel, commit_cancel);
pub(crate) static REQUEST_CREATE: RequestCreate = RequestCreate;
pub(crate) static REQUEST_ATTACH_FILES: RequestAttachFiles = RequestAttachFiles;
pub(crate) static REQUEST_SUBMIT: RequestSubmit = RequestSubmit;
pub(crate) static REQUEST_CANCEL: RequestCancel = RequestCancel;

fn text_prop() -> Value {
    json!({"type":"string"})
}

fn line_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "description": text_prop(), "external_item_ref": text_prop(),
        "quantity": text_prop(), "unit": text_prop(),
        "estimated_unit_price": text_prop()
    }})
}

pub(crate) fn create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","title"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "title": text_prop(), "justification": text_prop(), "needed_on": text_prop(),
        "currency_code": text_prop(), "category": text_prop(),
        "custom_fields":{"type":"object","additionalProperties":true,"x-bilibi-literal-json":true,"description":"Patch of tenant-defined values for record type purchase_request. Omit or send an empty object to store nothing."},
        "lines":{"type":"array","items": line_schema()},
        "files": inline_files_schema("Optional photos or files to attach to the draft purchase request (at most 20 files, 8 MiB total decoded).")
    }})
}

pub(crate) fn attach_files_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "files": inline_files_schema("Photos or files to attach to the draft purchase request (at most 20 files total on the request, 8 MiB total decoded per call).")
    }})
}

pub(crate) fn submit_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "expected":{"type":"string","maxLength":64}
    }})
}

pub(crate) fn reason_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1},
        "reason": text_prop()
    }})
}
