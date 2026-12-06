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
    pub(crate) fn text(&self, field: &str) -> Result<&str> {
        self.0[field].as_str().ok_or(Error::Internal)
    }

    pub(crate) fn number(&self, field: &str) -> Result<i64> {
        self.0[field].as_i64().ok_or(Error::Internal)
    }

    pub(crate) fn flag(&self, field: &str) -> Result<bool> {
        self.0[field].as_bool().ok_or(Error::Internal)
    }
}

/// Like [`submit`], but a field refusal stays a field map so the page can
/// show each message under its field. A refusal that is not a field stays
/// under `record`.
pub(crate) async fn submit_fields(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    event: &str,
    contract: &'static str,
    input: Value,
) -> Result<std::result::Result<Wrote, BTreeMap<String, Vec<String>>>> {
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
                Ok(Err(BTreeMap::from([(
                    "record".into(),
                    vec!["Saved. The record is unavailable.".into()],
                )])))
            } else {
                Err(Error::Internal)
            }
        }
        Err(error) => field_map(error),
    }
}

fn field_map(
    error: bilibi_agent_api::Error,
) -> Result<std::result::Result<Wrote, BTreeMap<String, Vec<String>>>> {
    use bilibi_agent_api::Error as AgentError;
    match error {
        AgentError::Backend(error @ (Error::Unauthorized | Error::StepUpRequired { .. })) => {
            Err(error)
        }
        AgentError::InvalidInput(fields) => Ok(Err(fields)),
        AgentError::Forbidden | AgentError::Backend(Error::Forbidden) => {
            Ok(Err(one("record", PERMISSION)))
        }
        AgentError::NotFound | AgentError::Backend(Error::NotFound) => {
            Ok(Err(one("record", MISSING)))
        }
        AgentError::Backend(Error::Conflict) => Ok(Err(one("record", CHANGED))),
        AgentError::Backend(Error::Refused(text)) => Ok(Err(one("record", text))),
        AgentError::PlanRejected(response) => Ok(Err(one("record", plan_text(&response)))),
        _ => Err(Error::Internal),
    }
}

fn one(field: &str, message: impl Into<String>) -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([(field.into(), vec![message.into()])])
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

pub(crate) fn fields(company: i64, form: &HashMap<String, String>) -> Value {
    let mut value = Map::new();
    value.insert("company_id".into(), json!(company));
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
        "currency_code": input.currency_code,
        "category": input.category,
        "custom_fields": input.custom_fields,
        "lines": input.lines.iter().map(|line| json!({
            "description": line.description,
            "external_item_ref": line.external_item_ref,
            "quantity": line.quantity,
            "unit": line.unit,
            "estimated_unit_price": line.estimated_unit_price,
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
        "custom_fields": input.custom_fields,
        "lines": order_lines(&input.lines),
        "charges": input.charges.iter().map(|c| {
            let mut v = json!({
                "description": c.description,
                "charge_type": c.charge_type,
                "currency_code": c.currency_code,
                "amount": c.amount,
                "allocation_method": c.allocation_method,
            });
            if let Some(sid) = c.supplier_id {
                v["supplier_id"] = json!(sid);
            }
            v
        }).collect::<Vec<_>>(),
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
    });
    if let Some(supplier_id) = input.supplier_id {
        value["supplier_id"] = json!(supplier_id);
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
                "unit_weight": line.unit_weight,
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
