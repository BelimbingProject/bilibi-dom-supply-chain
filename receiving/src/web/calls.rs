//! The browser door of a Receiving write: the page event calls the same
//! reviewed operation AI Connect calls.
use super::Core;
use crate::contributions::PAGES;
use crate::NewReceipt;
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const PERMISSION: &str = "You no longer have permission to do that for this company.";
const MISSING: &str = "That company is no longer available.";
const CHANGED: &str = "This record changed. Review it and try again.";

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
    match core
        .contracts
        .submit(
            db,
            &Call {
                scope,
                credential,
                service: PAGES,
                event,
                contract,
            },
            input,
        )
        .await
    {
        Ok(value) => {
            let result = &value["result"];
            if result["record"].is_object() {
                Ok(Ok(Wrote(result["record"].clone())))
            } else if result["outcome"] == "saved" {
                Ok(Err("Saved. The record is unavailable.".into()))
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
        AgentError::Forbidden | AgentError::Backend(Error::Forbidden) => Ok(Err(PERMISSION.into())),
        AgentError::NotFound | AgentError::Backend(Error::NotFound) => Ok(Err(MISSING.into())),
        AgentError::Backend(Error::Conflict) => Ok(Err(CHANGED.into())),
        AgentError::Backend(Error::Refused(text)) => Ok(Err(text)),
        AgentError::PlanRejected(response) => Ok(Err(plan_text(&response))),
        _ => Err(Error::Internal),
    }
}

fn fields_text(fields: &BTreeMap<String, Vec<String>>) -> String {
    if fields.len() == 1 {
        if let Some(messages) = fields.get("record") {
            return messages.join(" ");
        }
    }
    if fields.is_empty() {
        return "Check the values entered.".into();
    }
    fields
        .iter()
        .flat_map(|(field, messages)| {
            let label = label(field);
            messages.iter().map(move |message| {
                if field == "record" {
                    message.clone()
                } else {
                    format!("{label} {message}.")
                }
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn label(field: &str) -> String {
    let name = field
        .strip_prefix("lines.")
        .and_then(|rest| rest.split_once('.'))
        .map(|(_, name)| format!("Lines {name}"))
        .unwrap_or_else(|| field.to_owned())
        .replace('_', " ");
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn plan_text(response: &Value) -> String {
    let error = &response["results"][0]["error"];
    if let Some(fields) = error["fields"].as_object() {
        let fields = fields
            .iter()
            .map(|(field, messages)| {
                (
                    field.clone(),
                    messages
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                )
            })
            .collect();
        return fields_text(&fields);
    }
    error["message"]
        .as_str()
        .unwrap_or("Check the values entered.")
        .to_owned()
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
