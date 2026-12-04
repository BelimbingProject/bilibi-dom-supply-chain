//! Shared pieces of the reviewed Purchasing operations: the company review,
//! refusal sentences and the plan-transaction gate.
use crate::{Outcome, Refusal};
use bilibi_agent_api::{json::Output, Error as AgentError, OperationClient, Result as AgentResult};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

#[macro_export]
macro_rules! agent_handler {
    ($type:ident, $preview:path, $commit:path) => {
        pub(crate) struct $type;
        impl bilibi_agent_api::WriteHandler for $type {
            fn owner(&self) -> &'static str {
                $crate::MODULE
            }
            fn audit_as_operation(&self) -> bool {
                true
            }
            fn requires_single_owner_plan(&self) -> bool {
                true
            }
            fn preview<'a>(
                &'a self,
                client: &'a dyn bilibi_agent_api::OperationClient,
                scope: &'a bilibi_tenancy::Scope,
                input: &'a serde_json::Value,
            ) -> bilibi_agent_api::OperationFuture<'a> {
                Box::pin(async move { $preview(client, scope, input).await.map(Into::into) })
            }
            fn commit<'a>(
                &'a self,
                tx: &'a mut bilibi_database::MutationTransaction<'_>,
                scope: &'a bilibi_tenancy::Scope,
                input: &'a serde_json::Value,
            ) -> bilibi_agent_api::OperationFuture<'a> {
                Box::pin(async move { $commit(tx, scope, input).await })
            }
        }
    };
}

pub(crate) fn record_output() -> Value {
    json!({"type":"object","description":"Saved record."})
}

pub(crate) fn id(input: &Value, field: &str) -> AgentResult<i64> {
    input[field]
        .as_i64()
        .filter(|value| *value > 0)
        .ok_or_else(|| bilibi_agent_api::invalid(field, "is invalid"))
}

pub(crate) fn db(error: Error) -> AgentError {
    match error {
        Error::Conflict => AgentError::Backend(Error::Conflict),
        Error::NotFound => AgentError::NotFound,
        Error::Unauthorized => AgentError::Backend(Error::Unauthorized),
        Error::Forbidden => AgentError::Forbidden,
        other => other.into(),
    }
}

pub(crate) fn archived() -> AgentError {
    AgentError::InvalidInput(std::collections::BTreeMap::from([(
        "record".into(),
        vec!["This company is archived; nothing in it can change.".into()],
    )]))
}

pub(crate) fn refusal(refusal: Refusal) -> AgentError {
    match refusal {
        Refusal::Invalid(errors) if errors.is_empty() => {
            AgentError::InvalidInput(std::collections::BTreeMap::from([(
                "record".into(),
                vec!["Check the values entered.".into()],
            )]))
        }
        Refusal::Invalid(errors) => {
            let mut fields = std::collections::BTreeMap::new();
            for error in errors {
                let field = error.line.map_or_else(
                    || error.field.to_owned(),
                    |line| format!("lines.{}.{}", line - 1, error.field),
                );
                fields
                    .entry(field)
                    .or_insert_with(Vec::new)
                    .push(error.message);
            }
            AgentError::InvalidInput(fields)
        }
        other => AgentError::InvalidInput(std::collections::BTreeMap::from([(
            "record".into(),
            vec![other.text()],
        )])),
    }
}

pub(crate) fn saved<T>(
    outcome: Result<Outcome<T>>,
    record: impl FnOnce(T) -> Value,
    can_view: bool,
) -> AgentResult<Output> {
    match outcome.map_err(db)? {
        Outcome::Saved(value) => Ok(disclose(record(value), can_view).into()),
        Outcome::Refused(reason) => Err(refusal(reason)),
        Outcome::CompanyArchived => Err(archived()),
    }
}

/// The page's view grant. A write capability does not reveal the saved row.
pub(crate) async fn can_view_sql(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
) -> AgentResult<bool> {
    match crate::authorize(client, scope, company_id, crate::VIEW).await {
        Ok(()) => Ok(true),
        Err(Error::Forbidden) => Ok(false),
        Err(error) => Err(db(error)),
    }
}

pub(crate) async fn can_view_client(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> AgentResult<bool> {
    match bilibi_company::authorize_work_target(client, scope, company_id, crate::VIEW).await {
        Ok(_) => Ok(true),
        Err(Error::Forbidden) => Ok(false),
        Err(error) => Err(db(error)),
    }
}

/// `record` is the browser's row. Without view, the caller gets the new id
/// and that the write saved, not the row's facts.
pub(crate) fn disclose(record: Value, can_view: bool) -> Value {
    if can_view {
        return json!({"record": record});
    }
    match record.get("id").and_then(Value::as_i64) {
        Some(id) => json!({"id": id, "outcome": "saved"}),
        None => json!({"outcome": "saved"}),
    }
}

/// Authorize the company for the dry run. The commit repeats the check under
/// the writable lock; this review writes nothing.
pub(crate) async fn review(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    capability: &str,
    summary: &str,
) -> AgentResult<Value> {
    let company_id = id(input, "company_id")?;
    bilibi_company::authorize_work_target(client, scope, company_id, capability)
        .await
        .map_err(db)?;
    let company = client
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL",
            &[&scope.tenant(), &company_id],
        )
        .await
        .map_err(db)?
        .ok_or(AgentError::NotFound)?;
    if company.get::<_, String>(0) == "archived" {
        return Err(archived());
    }
    Ok(json!({"summary": summary, "company_id": company_id}))
}

pub(crate) async fn review_record(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    capability: &str,
    summary: &str,
    id_field: &str,
) -> AgentResult<Value> {
    let mut reviewed = review(client, scope, input, capability, summary).await?;
    reviewed[id_field] = json!(id(input, id_field)?);
    if let Some(reason) = input.get("reason").and_then(Value::as_str) {
        reviewed["reason"] = json!(reason);
    }
    Ok(reviewed)
}

/// Gate, then run `$body` on this transaction. A macro so the write's future
/// borrows `tx` in the caller's async function; a closure cannot name that borrow.
macro_rules! company_write {
    ($tx:expr, $scope:expr, $company:expr, $capability:expr, $body:expr, $record:expr) => {{
        if !super::guard::open($tx, $scope, $company, $capability)
            .await
            .map_err(super::support::db)?
        {
            return Err(super::support::archived());
        }
        let can_view = super::support::can_view_sql($tx.sql(), $scope, $company).await?;
        super::support::saved($body.await, $record, can_view)
    }};
}
pub(crate) use company_write;
