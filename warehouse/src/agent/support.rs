//! Company review, refusal sentences and plan-transaction gates for Warehouse.
use crate::authorize;
use crate::{Outcome, Refusal};
use bilibi_agent_api::{json::Output, Error as AgentError, OperationClient, Result as AgentResult};
use bilibi_company::WriteError;
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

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
pub(crate) use agent_handler;

pub(crate) fn record_output() -> Value {
    json!({"type":"object","description":"Saved record."})
}

/// Input of a picking or packing list cancellation.
pub(crate) fn cancel_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id", "expected_revision", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}

pub(crate) fn id(input: &Value, field: &str) -> AgentResult<i64> {
    input[field]
        .as_i64()
        .filter(|value| *value > 0)
        .ok_or_else(|| bilibi_agent_api::invalid(field, "is invalid"))
}

pub(crate) fn expected_revision(input: &Value) -> AgentResult<i32> {
    input
        .get("expected_revision")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| bilibi_agent_api::invalid("expected_revision", "is invalid"))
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
    if scope.channel() == bilibi_tenancy::Channel::Web {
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

pub(crate) async fn open(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<bool> {
    authorize(tx.sql(), scope, company_id, crate::VIEW).await?;
    authorize(tx.sql(), scope, company_id, capability).await?;
    match bilibi_company::require_writable(tx.sql(), scope, company_id, true).await {
        Ok(_) => Ok(true),
        Err(WriteError::Archived) => Ok(false),
        Err(WriteError::NotFound) => Err(Error::NotFound),
        Err(WriteError::Access(error)) => Err(error),
        Err(_) => Err(Error::Internal),
    }
}

pub(crate) async fn review(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    capability: &str,
    summary: &str,
) -> AgentResult<Value> {
    let company_id = id(input, "company_id")?;
    crate::authorize(client, scope, company_id, crate::VIEW)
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

macro_rules! company_write {
    ($tx:expr, $scope:expr, $company:expr, $capability:expr, $body:expr, $record:expr) => {{
        if !super::support::open($tx, $scope, $company, $capability)
            .await
            .map_err(super::support::db)?
        {
            return Err(super::support::archived());
        }
        super::support::saved($scope, $body.await, $record)
    }};
}
pub(crate) use company_write;
