//! Amendment editor on Bilimbi's OrderLive record home. The reviewed operation
//! owns every rule; this caller retains the exact input and session-bound plan.
use super::{render, text, Core, Flash};
use crate::{agent_operations::AMEND, contributions::PAGES, Order, TaxCode};
use askama::Template;
use bilibi_agent_api::{page::Call, Error as OperationError};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, BuiltinColumn, Button, ButtonVariant, Choice, Fact, Facts, Field, FlexRow, FlexTable,
    Form, Html, InputKind, ListColumns, Modal, ModalWidth, RowMode, SectionHeading,
};
use serde_json::{json, Value};

const LINE_FIELDS: [(&str, &str); 9] = [
    ("description", "Description"),
    ("external_item_ref", "Item reference"),
    ("quantity", "Quantity"),
    ("unit", "Unit"),
    ("unit_price", "Unit price"),
    ("unit_weight", "Unit weight"),
    ("tax_code_id", "Tax code"),
    ("requested_on", "Requested date"),
    ("confirmed_on", "Confirmed date"),
];
struct Review {
    input: Value,
    response: Value,
    before_columns: ListColumns,
    after_columns: ListColumns,
}
pub(super) struct Editor {
    input: Value,
    taxes: Vec<TaxCode>,
    review: Option<Review>,
    flash: Flash,
}
#[derive(Template)]
#[template(path = "order_amend_fields.html")]
struct Fields {
    headers: Vec<Html>,
    lines: Vec<(String, Vec<Html>, Html)>,
}
#[derive(Template)]
#[template(path = "order_amend_body.html")]
struct Body {
    parts: Vec<Html>,
}
#[derive(Template)]
#[template(path = "order_amend_buttons.html")]
struct Buttons {
    buttons: Vec<Html>,
}

fn button(label: &str, event: &str, submit: bool, value: &str) -> Result<Html> {
    render(&Button {
        body: Html::text(label),
        event,
        button_type: if submit { "submit" } else { "button" },
        name: if submit { "draft_action" } else { "" },
        value,
        variant: if value == "review" || event == "amend_commit" {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Secondary
        },
        ..Button::default()
    })
}
impl Editor {
    pub(super) fn new(company_id: i64, order: &Order, taxes: Vec<TaxCode>) -> Self {
        Self {
            input: json!({"company_id":company_id,"order_id":order.id,
                "expected_amendment_count":order.amendment_count,"reason":"",
                "reference":order.reference.as_deref().unwrap_or_default(),
                "notes":order.notes.as_deref().unwrap_or_default(),
                "expected_on":order.expected_on.as_deref().unwrap_or_default(),
                "lines":order.lines.iter().map(|line| json!({
                    "description":line.description,"external_item_ref":line.external_item_ref,
                    "quantity":line.quantity.to_string(),"unit":line.unit,
                    "unit_price":line.unit_price.to_string(),
                    "unit_weight":line.unit_weight.map(|w| w.to_string()),
                    "requested_on":line.requested_on,"confirmed_on":line.confirmed_on,
                    "tax_code_id":line.tax_code_id
                })).collect::<Vec<_>>() }),
            taxes,
            review: None,
            flash: Flash::default(),
        }
    }
    pub(super) fn clear_flash(&mut self, payload: &Value) {
        self.flash.clear(payload.get("key").and_then(Value::as_str));
    }
    fn capture(&mut self, payload: &Value) {
        for key in ["reason", "reference", "notes", "expected_on"] {
            self.input[key] = json!(text(payload, key));
        }
        for (index, line) in self.input["lines"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .enumerate()
        {
            for (key, _) in LINE_FIELDS {
                let value = text(payload, &format!("line_{index}_{key}"));
                line[key] = if key == "tax_code_id" {
                    if value.is_empty() {
                        Value::Null
                    } else {
                        params::positive_id(Some(value))
                            .map_or_else(|| json!(value), |id| json!(id))
                    }
                } else {
                    json!(value)
                };
            }
            if line["tax_code_id"].is_null() {
                line.as_object_mut().unwrap().remove("tax_code_id");
            }
        }
    }
    pub(super) async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        core: &Core,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        let event = text(payload, "type");
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract: AMEND,
        };
        match event {
            "amend_before_grid" | "amend_after_grid" => {
                if let Some(review) = &mut self.review {
                    let columns = if event == "amend_before_grid" {
                        &mut review.before_columns
                    } else {
                        &mut review.after_columns
                    };
                    columns.handle(
                        &params::string_values_checked(payload, params::FIELD_LIMIT)
                            .map_err(bilibi_database::Error::refused)?,
                    );
                }
            }
            "amend_edit" => {
                self.review = None;
                if let Some(object) = self.input.as_object_mut() {
                    object.remove("expected_pricing");
                }
            }
            "amend_review" if self.review.is_none() => {
                if let Some(object) = self.input.as_object_mut() {
                    object.remove("expected_pricing");
                }
                self.capture(payload);
                let action = text(payload, "draft_action");
                if action == "add" {
                    self.input["lines"].as_array_mut().unwrap().push(json!({}));
                    return Ok(false);
                }
                if let Some(index) = action
                    .strip_prefix("remove_")
                    .and_then(|v| v.parse::<usize>().ok())
                {
                    let lines = self.input["lines"].as_array_mut().unwrap();
                    if index < lines.len() {
                        lines.remove(index);
                    }
                    return Ok(false);
                }
                match core.contracts.preview(db, &call, self.input.clone()).await {
                    Ok(response) if response["valid"] == true => {
                        self.flash = Flash::default();
                        let preview = &response["results"][0]["preview"]["result"];
                        let before_columns =
                            review_columns("amend-before-lines", &preview["before"]["lines"])?;
                        let after_columns =
                            review_columns("amend-after-lines", &preview["after"]["lines"])?;
                        let mut input = self.input.clone();
                        if let Some(pricing) = preview["pricing_revision"].as_str() {
                            input["expected_pricing"] = json!(pricing);
                        }
                        self.review = Some(Review {
                            before_columns,
                            after_columns,
                            input,
                            response,
                        });
                    }
                    Ok(response) => self.flash.error(preview_errors(&response)),
                    Err(error) => self.flash.error(operation_error(error)),
                }
            }
            "amend_commit" => {
                // Taking the review prevents replay and automatic retry after any outcome.
                if let Some(review) = self.review.take() {
                    match core.contracts.commit(db, &call, review.input).await {
                        Ok(_) => return Ok(true),
                        Err(error) => self.flash.error(operation_error(error)),
                    }
                }
            }
            _ => {}
        }
        Ok(false)
    }
    pub(super) fn render(&self, context: &bilibi_datetime::DisplayContext) -> Result<Html> {
        let parts = if let Some(review) = &self.review {
            let response = &review.response;
            let preview = &response["results"][0]["preview"]["result"];
            let summary = facts(
                context,
                "amend-review-summary",
                &json!({
                    "Reason": preview["reason"],
                    "All current lines replaced": preview["replaces_all_lines"],
                    "Approval required": preview["requires_approval"],
                    "Mark as sent again": preview["after"]["sending_cleared"],
                }),
                None,
            )?;
            vec![
                summary,
                render(&SectionHeading {
                    title: "Current order",
                    ..SectionHeading::default()
                })?,
                facts(
                    context,
                    "amend-before",
                    &preview["before"],
                    Some((&review.before_columns, "amend_before_grid")),
                )?,
                render(&SectionHeading {
                    title: "After amendment",
                    ..SectionHeading::default()
                })?,
                facts(
                    context,
                    "amend-after",
                    &preview["after"],
                    Some((&review.after_columns, "amend_after_grid")),
                )?,
                render(&Buttons {
                    buttons: vec![
                        button("Cancel", "amend_cancel", false, "")?,
                        button("Back to changes", "amend_edit", false, "")?,
                        button("Confirm amendment", "amend_commit", false, "")?,
                    ],
                })?,
            ]
        } else {
            let headers = [
                ("reason", "Reason", 500),
                ("reference", "Supplier reference", 100),
                ("expected_on", "Expected delivery", 10),
                ("notes", "Notes", 1000),
            ]
            .into_iter()
            .map(|(key, label, max)| {
                let mut field = Field::named(key)
                    .id(format!("amend-{key}"))
                    .label(label)
                    .kind(if key == "expected_on" {
                        InputKind::Date
                    } else {
                        InputKind::Text
                    })
                    .value(self.input[key].as_str().unwrap_or_default())
                    .attr("maxlength", &max.to_string());
                if key == "reason" {
                    field = field.required();
                }
                render(&field)
            })
            .collect::<Result<Vec<_>>>()?;
            let lines = self.input["lines"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    let fields = LINE_FIELDS
                        .iter()
                        .map(|(key, label)| {
                            let field = Field::named(format!("line_{index}_{key}"))
                                .id(format!("amend-line-{index}-{key}"))
                                .label(*label)
                                .value(if line[*key].is_null() {
                                    String::new()
                                } else {
                                    display(&line[*key])
                                });
                            let field = if matches!(*key, "description" | "quantity" | "unit") {
                                field.required()
                            } else {
                                field
                            };
                            let field = if matches!(*key, "requested_on" | "confirmed_on") {
                                field.kind(InputKind::Date)
                            } else if *key == "tax_code_id" {
                                field.kind(InputKind::Select).prompt("None").options(
                                    self.taxes
                                        .iter()
                                        .map(|tax| Choice::new(&tax.code, tax.id.to_string()))
                                        .collect(),
                                )
                            } else {
                                field
                            };
                            render(&field)
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((
                        format!("Line {}", index + 1),
                        fields,
                        button("Remove line", "", true, &format!("remove_{index}"))?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            let form = render(&Form {
                id: "order-amend-form",
                event: "amend_review",
                body: render(&Fields { headers, lines })?,
                actions: render(&Buttons {
                    buttons: vec![
                        button("Cancel", "amend_cancel", false, "")?,
                        button("Add line", "", true, "add")?,
                        button("Review amendment", "", true, "review")?,
                    ],
                })?,
                ..Form::default()
            })?;
            vec![form]
        };
        render(&Modal {
            id: "order-amend-editor",
            title: if self.review.is_some() {
                "Review purchase order amendment"
            } else {
                "Amend purchase order"
            },
            cancel_event: "amend_cancel",
            width: ModalWidth::Wide,
            description: "",
            flash: Some(self.flash.map()),
            body: render(&Body { parts })?,
            ..Modal::default()
        })
    }
}
fn display(value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::String(text) => text.clone(),
        Value::Bool(v) => if *v { "Yes" } else { "No" }.into(),
        other => other.to_string(),
    }
}
// Render every owner fact, including line identities and resolved taxes. Do not
// rebuild a preview from the draft: it would omit the owner's resolved facts.
fn review_columns(id: &str, lines: &Value) -> Result<ListColumns> {
    let lines = lines.as_array().ok_or(Error::Internal)?;
    let keys: std::collections::BTreeSet<_> = lines
        .iter()
        .filter_map(Value::as_object)
        .flat_map(|line| line.keys().cloned())
        .collect();
    let mut keys: Vec<_> = keys.into_iter().collect();
    keys.sort_by_key(|key| match key.as_str() {
        "line_number" => 0,
        "description" => 1,
        "requested_on" => 2,
        "confirmed_on" => 3,
        _ => 4,
    });
    let mut columns = ListColumns::projection(
        id,
        keys.iter()
            .map(|key| BuiltinColumn::new(key, &review_label(key)))
            .collect(),
    )
    .map_err(|_| Error::Internal)?;
    columns.zoom = RowMode::Compact.zoom();
    Ok(columns)
}
fn review_label(key: &str) -> String {
    match key {
        "requested_on" => "Requested".into(),
        "confirmed_on" => "Confirmed".into(),
        "expected_on" => "Expected delivery".into(),
        _ => key.replace('_', " "),
    }
}

fn facts(
    context: &bilibi_datetime::DisplayContext,
    id: &str,
    value: &Value,
    table: Option<(&ListColumns, &str)>,
) -> Result<Html> {
    let object = value.as_object().ok_or(Error::Internal)?;
    let titles: Vec<_> = object.keys().map(|key| review_label(key)).collect();
    let mut items = Vec::new();
    let mut tables = Vec::new();
    for ((key, value), title) in object.iter().zip(&titles) {
        if let Some(lines) = value.as_array() {
            let (columns, event) = table.ok_or(Error::Internal)?;
            let rows = lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    line.as_object().into_iter().flatten().fold(
                        FlexRow::new(format!("{id}-{i}")),
                        |row, (key, value)| match key.as_str() {
                            "requested_on" | "confirmed_on" => {
                                row.cell(key, super::date_cell(context, value.as_str()))
                            }
                            _ => row.slot(key, Html::text(&display(value))),
                        },
                    )
                })
                .collect();
            let table_id = format!("{id}-{key}");
            let mut table = FlexTable::new(&table_id, columns.flex_columns(), rows);
            table.event = event;
            table.caption = "Order lines";
            table.phone_columns = vec![
                "description",
                "requested_on",
                "confirmed_on",
                "quantity",
                "unit_price",
            ];
            table.zoom = columns.zoom;
            tables.push(render(&SectionHeading {
                title: "Lines",
                ..SectionHeading::default()
            })?);
            tables.push(render(&table)?);
        } else {
            items.push(Fact {
                title,
                value: if key == "expected_on" {
                    Html::text(&super::format_date(context, &display(value)))
                } else {
                    Html::text(&display(value))
                },
                ..Fact::default()
            });
        }
    }
    let mut parts = vec![render(&Facts { id, items })?];
    parts.extend(tables);
    render(&Body { parts })
}
fn preview_errors(response: &Value) -> String {
    let entry = if response.is_array() {
        &response[0]
    } else {
        &response["results"][0]
    };
    let error = &entry["error"];
    if let Some(sentence) = error["fields"]["record"][0].as_str() {
        return sentence.to_owned();
    }
    if let Some(fields) = error["fields"].as_object() {
        return fields
            .iter()
            .flat_map(|(field, messages)| {
                messages
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(move |message| format!("{}: {message}", field.replace('_', " ")))
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    match error["reason"].as_str() {
        Some("record_changed") => {
            return bilibi_ui::stale_record().into();
        }
        Some("missing_capability") => {
            return bilibi_ui::forbidden("amend this order");
        }
        _ => {}
    }
    match error["code"].as_str() {
        Some("record_changed") => bilibi_ui::stale_record().into(),
        Some("missing_capability") => bilibi_ui::forbidden("amend this order"),
        Some("not_found") => "This order is no longer available.".into(),
        _ => "This amendment cannot be reviewed. Cancel and open the order again.".into(),
    }
}
fn operation_error(error: OperationError) -> String {
    match error {
        OperationError::InvalidInput(fields) => {
            if let Some(messages) = fields.get("record") {
                return messages.join(" ");
            }
            fields
                .values()
                .flatten()
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        }
        OperationError::PlanRejected(response) => preview_errors(&response),
        OperationError::Forbidden | OperationError::Backend(Error::Forbidden) => {
            bilibi_ui::forbidden("amend this order")
        }
        OperationError::NotFound | OperationError::Backend(Error::NotFound) => {
            "This order is no longer available.".into()
        }
        OperationError::Backend(Error::Conflict) => bilibi_ui::stale_record().into(),
        _ => "The amendment could not be confirmed. Check the order before trying again.".into(),
    }
}
