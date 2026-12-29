//! The browser door of a Receiving write: the page event calls the same
//! reviewed operation AI Connect calls.
use super::Core;
use crate::contributions::PAGES;
use crate::NewReceipt;
use bilibi_agent_api::{page::Call, ContractFileRef};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MISSING: &str = "That company is no longer available.";

pub(super) fn permission() -> String {
    bilibi_ui::forbidden("do that for this company")
}

pub(crate) struct Wrote(Value);

impl Wrote {
    pub(crate) fn text(&self, field: &str) -> Result<&str> {
        self.0[field].as_str().ok_or(Error::Internal)
    }

    pub(crate) fn number(&self, field: &str) -> Result<i64> {
        self.0[field].as_i64().ok_or(Error::Internal)
    }
}

pub(crate) async fn submit(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    event: &str,
    contract: &'static str,
    input: Value,
) -> Result<std::result::Result<Wrote, String>> {
    submit_with_files(db, core, scope, credential, event, contract, input, &[]).await
}

pub(crate) async fn submit_with_files(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    event: &str,
    contract: &'static str,
    input: Value,
    files: &[ContractFileRef<'_>],
) -> Result<std::result::Result<Wrote, String>> {
    match core
        .contracts
        .submit_with_files(
            db,
            &Call {
                scope,
                credential,
                service: PAGES,
                event,
                contract,
            },
            input,
            files,
        )
        .await
    {
        Ok(value) => {
            let result = &value["result"];
            if result["record"].is_object() {
                Ok(Ok(Wrote(result["record"].clone())))
            } else {
                Err(Error::Internal)
            }
        }
        Err(error) => flash(error),
    }
}

fn flash(error: bilibi_agent_api::Error) -> Result<std::result::Result<Wrote, String>> {
    use bilibi_agent_api::Error as AgentError;
    match error {
        AgentError::Backend(error @ (Error::Unauthorized | Error::StepUpRequired { .. })) => {
            Err(error)
        }
        AgentError::InvalidInput(fields) => Ok(Err(fields_text(&fields))),
        AgentError::Forbidden | AgentError::Backend(Error::Forbidden) => Ok(Err(permission())),
        AgentError::NotFound | AgentError::Backend(Error::NotFound) => Ok(Err(MISSING.into())),
        AgentError::Backend(Error::Conflict) => Ok(Err(bilibi_ui::stale_record().into())),
        AgentError::Backend(Error::Refused(text)) => Ok(Err(text)),
        _ => Err(Error::Internal),
    }
}

fn fields_text(fields: &BTreeMap<String, Vec<String>>) -> String {
    let mut errors = Vec::new();
    for (field, messages) in fields {
        let (line, key) = field
            .strip_prefix("lines.")
            .and_then(|rest| rest.split_once('.'))
            .and_then(|(index, key)| {
                let number = index.parse::<usize>().ok()?.checked_add(1)?;
                Some((Some(number), key))
            })
            .unwrap_or((None, field.as_str()));
        for message in messages {
            let text = if field == "record" {
                message.clone()
            } else {
                crate::validate::field_message(key, line, message)
            };
            errors.push((line, text));
        }
    }
    if errors.is_empty() {
        return "Check the values entered.".into();
    }
    errors.sort_by_key(|(line, _)| *line);
    errors
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn tolerance(company: i64, percent: &str) -> Value {
    json!({"company_id": company, "over_receipt_tolerance_percent": percent})
}

pub(crate) fn receipt(company: i64, input: &NewReceipt) -> Value {
    let mut value = json!({
        "company_id": company,
        "order_id": input.order_id,
        "supplier_reference": input.supplier_reference,
        "notes": input.notes,
        "lines": input.lines.iter().map(|line| json!({
            "order_line_id": line.order_line_id,
            "received_quantity": line.received_quantity,
            "rejected_quantity": line.rejected_quantity,
            "rejection_reason": line.rejection_reason,
        })).collect::<Vec<_>>(),
    });
    if let Some(received_on) = &input.received_on {
        value["received_on"] = json!(received_on);
    }
    value
}

pub(crate) fn action(company: i64, id: i64, reason: Option<&str>) -> Value {
    let mut value = json!({"company_id": company, "receipt_id": id});
    if let Some(reason) = reason {
        value["reason"] = json!(reason);
    }
    value
}

#[test]
fn receipt_fields_use_the_editor_labels_and_one_based_rows() {
    let fields = BTreeMap::from([
        (
            "lines.2.received_quantity".into(),
            vec!["cannot be negative".into()],
        ),
        (
            "lines.1.rejection_reason".into(),
            vec!["is required when goods are rejected".into()],
        ),
    ]);
    assert_eq!(fields_text(&fields), "Line 2: Rejection reason is required when goods are rejected. Line 3: Accepted quantity cannot be negative.");
}
