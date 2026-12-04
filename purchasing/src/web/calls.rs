//! The browser door of a Purchasing write: the page event calls the same
//! reviewed operation AI Connect calls.
use super::Core;
use crate::contributions::PAGES;
use crate::{NewOrder, NewOrderLine, NewRequest, OrderFromRequest};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

const PERMISSION: &str = "You no longer have permission to do that for this company.";
const MISSING: &str = "That company is no longer available.";
const CHANGED: &str = "This record changed. Review it and try again.";

pub(crate) struct Wrote(Value);

impl Wrote {
    pub(crate) fn text(&self, field: &str) -> String {
        match &self.0[field] {
            Value::String(value) => value.clone(),
            Value::Bool(value) => value.to_string(),
            Value::Number(value) => value.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }

    pub(crate) fn flag(&self, field: &str) -> bool {
        self.0[field].as_bool().unwrap_or(false)
    }

    pub(crate) fn number(&self, field: &str) -> i64 {
        self.0[field].as_i64().unwrap_or(0)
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
        Ok(value) => Ok(Ok(Wrote(value["result"]["record"].clone()))),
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

pub(crate) fn fields(company: i64, form: &HashMap<String, String>, active: bool) -> Value {
    let mut value = Map::new();
    value.insert("company_id".into(), json!(company));
    value.insert("active".into(), json!(active));
    for (key, text) in form {
        value.insert(key.clone(), json!(text));
    }
    Value::Object(value)
}

pub(crate) fn flagged(company: i64, id_field: &str, id: i64, active: bool) -> Value {
    let mut value = json!({"company_id": company, "active": active});
    value[id_field] = json!(id);
    value
}

pub(crate) fn request(company: i64, input: &NewRequest) -> Value {
    json!({
        "company_id": company,
        "title": input.title,
        "justification": input.justification,
        "needed_on": input.needed_on,
        "lines": input.lines.iter().map(|line| json!({
            "description": line.description,
            "external_item_ref": line.external_item_ref,
            "quantity": line.quantity,
            "unit": line.unit,
        })).collect::<Vec<_>>(),
    })
}

pub(crate) fn order(company: i64, input: &NewOrder) -> Value {
    let mut value = json!({
        "company_id": company,
        "currency_code": input.currency_code,
        "reference": input.reference,
        "notes": input.notes,
        "expected_on": input.expected_on,
        "lines": order_lines(&input.lines),
    });
    if let Some(supplier_id) = input.supplier_id {
        value["supplier_id"] = json!(supplier_id);
    }
    value
}

pub(crate) fn from_request(company: i64, request_id: i64, input: &OrderFromRequest) -> Value {
    let mut value = json!({
        "company_id": company,
        "request_id": request_id,
        "currency_code": input.currency_code,
        "reference": input.reference,
        "notes": input.notes,
        "expected_on": input.expected_on,
    });
    if let Some(supplier_id) = input.supplier_id {
        value["supplier_id"] = json!(supplier_id);
    }
    if let Some(lines) = &input.lines {
        value["lines"] = order_lines(lines);
    }
    value
}

fn order_lines(lines: &[NewOrderLine]) -> Value {
    json!(lines
        .iter()
        .map(|line| {
            let mut value = json!({
                "description": line.description,
                "external_item_ref": line.external_item_ref,
                "quantity": line.quantity,
                "unit": line.unit,
                "unit_price": line.unit_price,
            });
            if let Some(tax_code_id) = line.tax_code_id {
                value["tax_code_id"] = json!(tax_code_id);
            }
            value
        })
        .collect::<Vec<_>>())
}

pub(crate) fn action(company: i64, id_field: &str, id: i64, reason: Option<&str>) -> Value {
    let mut value = json!({"company_id": company});
    value[id_field] = json!(id);
    if let Some(reason) = reason {
        value["reason"] = json!(reason);
    }
    value
}
