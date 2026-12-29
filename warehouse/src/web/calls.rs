//! Shared PageContracts submission wrapper and JSON builders for Warehouse.
use super::Core;
use crate::contributions::PAGES;
use crate::{NewReceipt, NewShipment, NewTransferOrder, TransferOrderChanges};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MISSING: &str = "That company is no longer available.";

pub(crate) struct Wrote(Value);

impl Wrote {
    pub(crate) fn number(&self, field: &str) -> Result<i64> {
        self.0[field].as_i64().ok_or(Error::Internal)
    }

    pub(crate) fn text_opt(&self, field: &str) -> Option<&str> {
        self.0[field].as_str()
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
        AgentError::Forbidden | AgentError::Backend(Error::Forbidden) => {
            Ok(Err(bilibi_ui::forbidden("do that for this company")))
        }
        AgentError::NotFound | AgentError::Backend(Error::NotFound) => Ok(Err(MISSING.into())),
        AgentError::Backend(Error::Conflict) => Ok(Err(bilibi_ui::stale_record().into())),
        AgentError::Backend(Error::Refused(text)) => Ok(Err(text)),
        AgentError::PlanRejected(response) => Ok(Err(plan_text(&response))),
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

pub(crate) fn configure(company: i64, code: &str) -> Value {
    let trimmed = code.trim();
    json!({
        "company_id": company,
        "in_transit_location_code": if trimmed.is_empty() { Value::Null } else { json!(trimmed) },
    })
}

pub(crate) fn create(company: i64, input: &NewTransferOrder) -> Value {
    let mut value = json!({
        "company_id": company,
        "source_location_code": input.source_location_code,
        "destination_location_code": input.destination_location_code,
        "in_transit_location_code": input.in_transit_location_code,
        "reference": input.reference,
        "notes": input.notes,
        "lines": input.lines.iter().map(|line| json!({
            "item_ref": line.item_ref,
            "description": line.description,
            "unit": line.unit,
            "ordered_quantity": line.ordered_quantity,
        })).collect::<Vec<_>>(),
    });
    if let Some(date) = &input.expected_ship_on {
        if !date.trim().is_empty() {
            value["expected_ship_on"] = json!(date);
        }
    }
    if let Some(date) = &input.expected_receive_on {
        if !date.trim().is_empty() {
            value["expected_receive_on"] = json!(date);
        }
    }
    value
}

pub(crate) fn update(
    company: i64,
    order_id: i64,
    revision: i32,
    input: &TransferOrderChanges,
) -> Value {
    let mut value = json!({
        "company_id": company,
        "transfer_order_id": order_id,
        "expected_revision": revision,
    });
    if let Some(v) = &input.source_location_code {
        value["source_location_code"] = json!(v);
    }
    if let Some(v) = &input.destination_location_code {
        value["destination_location_code"] = json!(v);
    }
    if let Some(v) = &input.in_transit_location_code {
        value["in_transit_location_code"] = json!(v);
    }
    if let Some(v) = &input.expected_ship_on {
        value["expected_ship_on"] = json!(v);
    }
    if let Some(v) = &input.expected_receive_on {
        value["expected_receive_on"] = json!(v);
    }
    if let Some(v) = &input.reference {
        value["reference"] = json!(v);
    }
    if let Some(v) = &input.notes {
        value["notes"] = json!(v);
    }
    if let Some(lines) = &input.lines {
        value["lines"] = json!(lines
            .iter()
            .map(|line| json!({
                "item_ref": line.item_ref,
                "description": line.description,
                "unit": line.unit,
                "ordered_quantity": line.ordered_quantity,
            }))
            .collect::<Vec<_>>());
    }
    value
}

pub(crate) fn ship(company: i64, order_id: i64, revision: i32, input: &NewShipment) -> Value {
    let mut value = json!({
        "company_id": company,
        "transfer_order_id": order_id,
        "expected_revision": revision,
        "carrier_reference": input.carrier_reference,
        "notes": input.notes,
        "lines": input.lines.iter().map(|line| json!({
            "transfer_order_line_id": line.transfer_order_line_id,
            "lot_code": line.lot_code,
            "quantity": line.quantity,
        })).collect::<Vec<_>>(),
    });
    if let Some(date) = &input.shipped_on {
        if !date.trim().is_empty() {
            value["shipped_on"] = json!(date);
        }
    }
    value
}

pub(crate) fn receive(company: i64, order_id: i64, revision: i32, input: &NewReceipt) -> Value {
    let mut value = json!({
        "company_id": company,
        "transfer_order_id": order_id,
        "expected_revision": revision,
        "notes": input.notes,
        "lines": input.lines.iter().map(|line| json!({
            "shipment_line_id": line.shipment_line_id,
            "quantity": line.quantity,
        })).collect::<Vec<_>>(),
    });
    if let Some(date) = &input.received_on {
        if !date.trim().is_empty() {
            value["received_on"] = json!(date);
        }
    }
    value
}

pub(crate) fn reason_action(company: i64, order_id: i64, revision: i32, reason: &str) -> Value {
    json!({
        "company_id": company,
        "transfer_order_id": order_id,
        "expected_revision": revision,
        "reason": reason,
    })
}

#[test]
fn transfer_refusal_matches_the_contract_and_keeps_each_error() {
    let line = crate::NewTransferOrderLine {
        item_ref: "A".into(),
        unit: "box".into(),
        ordered_quantity: "1".into(),
        ..Default::default()
    };
    let mut second = line.clone();
    second.item_ref.clear();
    second.ordered_quantity = "0".into();
    let Err(reason) = crate::validate::order_lines(&[line, second]) else {
        panic!("a blank item and zero quantity must be refused")
    };
    let fields = BTreeMap::from([
        ("lines.1.item_ref".into(), vec!["is required".into()]),
        (
            "lines.1.ordered_quantity".into(),
            vec!["must be greater than 0".into()],
        ),
    ]);
    assert_eq!(
        reason.text(),
        "Line 2: Item reference is required. Line 2: Quantity must be greater than 0."
    );
    assert_eq!(fields_text(&fields), reason.text());
}
