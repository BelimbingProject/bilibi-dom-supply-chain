//! Shared pieces of the reviewed Purchasing operations: the company review,
//! refusal sentences and the plan-transaction gate.
use crate::{Outcome, Refusal};
use bilibi_agent_api::{json::Output, Error as AgentError, OperationClient, Result as AgentResult};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};

#[macro_export]
macro_rules! agent_handler {
    ($type:ident, $preview:path, $commit:path $(, review_binding = $field:literal)?) => {
        pub(crate) struct $type;
        impl bilibi_agent_api::WriteHandler for $type {
            fn owner(&self) -> &'static str {
                $crate::MODULE
            }
            fn audit_as_operation(&self) -> bool {
                true
            }
            $(
                fn review_binding(&self) -> Option<&'static str> {
                    Some($field)
                }
            )?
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

pub(crate) fn check_revision(input: &Value, revision: &str) -> AgentResult<()> {
    if input["expected_revision"].as_str() == Some(revision) {
        Ok(())
    } else {
        Err(db(Error::Conflict))
    }
}

pub(crate) fn check_pricing(input: &Value, current: &str) -> AgentResult<()> {
    if let Some(expected) = input.get("expected_pricing") {
        if expected.as_str() != Some(current) {
            return Err(db(Error::Conflict));
        }
    }
    Ok(())
}

pub(crate) fn sql_refusal<T>(
    scope: &Scope,
    result: std::result::Result<T, Refusal>,
) -> AgentResult<T> {
    result.map_err(|reason| refusal(scope, reason))
}

pub(crate) fn decision_schema(mut schema: Value) -> Value {
    schema["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("expected_revision"));
    schema["properties"]["expected_revision"] = json!({
        "type": "string",
        "description": "The revision from the list row being reviewed."
    });
    schema
}

pub(crate) fn record_output() -> Value {
    json!({"type":"object","description":"Saved record."})
}

/// The optional custom-field patch of a create or update input.
pub(crate) fn custom_fields(input: &Value) -> Map<String, Value> {
    match &input["custom_fields"] {
        Value::Object(fields) => fields.clone(),
        _ => Map::new(),
    }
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

pub(crate) fn refusal(scope: &Scope, refusal: Refusal) -> AgentError {
    // An invalid record stays a field map on the web channel too, so the
    // page can show each message under its field. Every other web refusal
    // is still one sentence.
    if scope.channel() == bilibi_tenancy::Channel::Web && !matches!(refusal, Refusal::Invalid(_)) {
        return bilibi_agent_api::invalid("record", refusal.text());
    }
    match refusal {
        Refusal::Invalid(errors) if errors.is_empty() => {
            AgentError::InvalidInput(std::collections::BTreeMap::from([(
                "record".into(),
                vec!["Check the values entered.".into()],
            )]))
        }
        Refusal::Invalid(errors) => {
            let mut fields = std::collections::BTreeMap::new();
            for error in &errors {
                let field = error.line.map_or_else(
                    || error.field.to_owned(),
                    |line| format!("lines.{}.{}", line - 1, error.field),
                );
                fields
                    .entry(field)
                    .or_insert_with(Vec::new)
                    .push(error.message.clone());
            }
            if scope.channel() == bilibi_tenancy::Channel::Web {
                fields.insert("record".into(), vec![Refusal::Invalid(errors).text()]);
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
    scope: &Scope,
    outcome: Result<Outcome<T>>,
    record: impl FnOnce(T) -> Value,
) -> AgentResult<Output> {
    match outcome.map_err(db)? {
        Outcome::Saved(value) => Ok(json!({"record": record(value)}).into()),
        Outcome::Refused(reason) => Err(refusal(scope, reason)),
        Outcome::CompanyArchived => Err(archived()),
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
    crate::authorize(
        client,
        scope,
        company_id,
        super::guard::read_key(capability),
    )
    .await
    .map_err(db)?;
    crate::authorize(client, scope, company_id, capability)
        .await
        .map_err(db)?;
    match bilibi_company::require_writable(client, scope, company_id, true).await {
        Ok(_) => {}
        Err(bilibi_company::WriteError::Archived) => return Err(archived()),
        Err(bilibi_company::WriteError::NotFound) => return Err(AgentError::NotFound),
        Err(bilibi_company::WriteError::Access(error)) => return Err(db(error)),
        Err(_) => return Err(db(Error::Internal)),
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
        super::support::saved($scope, $body.await, $record)
    }};
}
pub(crate) use company_write;
