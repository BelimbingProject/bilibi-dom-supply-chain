//! One form for a new request and corrections to a saved draft.
use super::line_editor::{FieldKind, LineEditor, LineField, LineKind};
use super::{render, text, Flash};
use crate::{NewRequest, NewRequestLine, Request};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Combobox, Field, FlashMap, Html, InputKind};
use serde_json::Value;
use std::collections::HashMap;

/// The purchase request dialog's line inputs, in the order of its columns
/// and of a pasted row.
static LINES: LineKind = LineKind {
    form: "request",
    noun: "purchase request",
    fields: &[
        LineField {
            name: "description",
            title: "Description",
            aria: "description",
            kind: FieldKind::Text,
        },
        LineField {
            name: "quantity",
            title: "Quantity",
            aria: "quantity",
            kind: FieldKind::Text,
        },
        LineField {
            name: "unit",
            title: "Unit",
            aria: "unit",
            kind: FieldKind::Text,
        },
        LineField {
            name: "estimated_unit_price",
            title: "Est. unit price",
            aria: "estimated unit price",
            kind: FieldKind::Text,
        },
        LineField {
            name: "external_item_ref",
            title: "Item reference",
            aria: "item reference",
            kind: FieldKind::Text,
        },
    ],
    add_event: "add_request_line",
    remove_event: "remove_request_line",
    paste_event: "paste_request_lines",
};

#[derive(Template)]
#[template(path = "request_draft.html")]
struct Modal<'a> {
    title: String,
    submit_event: &'static str,
    flash: FlashMap<'a>,
    company: Html,
    header_fields: Vec<Html>,
    justification: Field,
    custom: Vec<Html>,
    lines: Html,
    files: Html,
}

pub(super) struct RequestDraft {
    pub(super) form: HashMap<String, String>,
    lines: LineEditor,
    definitions: Vec<bilibi_custom_fields::Definition>,
    custom_controls: Vec<Html>,
    currency: Option<Combobox>,
    pub(super) revision: String,
    number: Option<i64>,
}
impl RequestDraft {
    pub(super) fn new() -> Self {
        Self {
            form: HashMap::new(),
            lines: LineEditor::new(&LINES),
            definitions: Vec::new(),
            custom_controls: Vec::new(),
            currency: None,
            revision: String::new(),
            number: None,
        }
    }
    pub(super) async fn edit(db: &Db, scope: &Scope, request: &Request) -> Result<Self> {
        let mut draft = Self::new();
        draft.number = Some(request.request_number);
        draft.revision = crate::agent_operations::requests::revision(request);
        draft.form = HashMap::from([
            ("request[title]".into(), request.title.clone()),
            (
                "request[needed_on]".into(),
                request.needed_on.clone().unwrap_or_default(),
            ),
            (
                "request[justification]".into(),
                request.justification.clone().unwrap_or_default(),
            ),
            (
                "request[currency_code]".into(),
                request.currency_code.clone().unwrap_or_default(),
            ),
            (
                "request[category]".into(),
                request.category.clone().unwrap_or_default(),
            ),
        ]);
        draft
            .lines
            .load(&mut draft.form, request.lines.len(), |index, put| {
                let line = &request.lines[index];
                put("description", line.description.clone());
                put(
                    "external_item_ref",
                    line.external_item_ref.clone().unwrap_or_default(),
                );
                put("quantity", line.quantity.normalize().to_string());
                put("unit", line.unit.clone());
                put(
                    "estimated_unit_price",
                    line.estimated_unit_price
                        .map(|p| p.normalize().to_string())
                        .unwrap_or_default(),
                );
            });
        let definitions = crate::custom::definitions(db, scope, crate::custom::REQUEST).await?;
        crate::custom::fill_form(
            &request.custom_fields,
            "request",
            &definitions,
            &mut draft.form,
        );
        draft.refresh(db, scope).await?;
        Ok(draft)
    }

    pub(super) async fn refresh(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        if self.currency.is_none() {
            self.currency = Some(
                crate::request_approval::currencies()?
                    .combobox(
                        &**db.get().await?,
                        scope,
                        "request-currency",
                        "request[currency_code]",
                        "Currency",
                    )
                    .await?,
            );
        }
        (self.definitions, self.custom_controls) =
            crate::custom::request_form(db, scope, true, &self.form).await?;
        Ok(())
    }

    pub(super) fn capture(&mut self, payload: &Value) {
        self.form = crate::custom::capture_form(payload, "request[");
        self.lines.keep_known(&mut self.form);
    }

    pub(super) fn line_event(&mut self, payload: &Value, flash: &mut Flash) {
        let kind = text(payload, "type");
        let refused = match kind {
            "add_request_line" => self.lines.add().err(),
            "remove_request_line" => {
                if let Ok(row) = text(payload, "line").parse::<u32>() {
                    self.lines.remove(&mut self.form, row);
                }
                None
            }
            _ => {
                let pasted = self
                    .lines
                    .paste(&mut self.form, |_, cell, _| Ok(cell.to_owned()));
                if pasted.is_ok() {
                    *flash = Flash::default();
                }
                pasted.err()
            }
        };
        if let Some(sentence) = refused {
            flash.error(sentence);
        }
    }

    pub(super) fn input(&mut self) -> NewRequest {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        // A row with nothing typed in it is not a line; any other row is sent
        // whole, so a missing description is refused under its own line.
        let lines = self.lines.take(&self.form, |v| NewRequestLine {
            description: v("description"),
            external_item_ref: v("external_item_ref"),
            quantity: v("quantity"),
            unit: v("unit"),
            estimated_unit_price: v("estimated_unit_price"),
        });
        NewRequest {
            title: value("request[title]"),
            justification: value("request[justification]"),
            needed_on: value("request[needed_on]"),
            currency_code: value("request[currency_code]"),
            category: value("request[category]"),
            lines,
            custom_fields: crate::custom::patch(&self.form, "request", &self.definitions),
        }
    }

    pub(super) fn render(&self, flash: &Flash, create: Option<(Html, Html)>) -> Result<Html> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let header_fields = vec![
            render(
                &Field::in_form("request", "title")
                    .label("Title")
                    .required()
                    .value(value("request[title]")),
            )?,
            render(
                &Field::in_form("request", "needed_on")
                    .label("Needed by")
                    .kind(InputKind::Date)
                    .value(value("request[needed_on]")),
            )?,
            render(
                &self
                    .currency
                    .clone()
                    .ok_or(Error::Internal)?
                    .value(&value("request[currency_code]")),
            )?,
            render(
                &Field::in_form("request", "category")
                    .label("Category")
                    .attr("maxlength", "100")
                    .value(value("request[category]")),
            )?,
        ];
        let justification = Field::in_form("request", "justification")
            .label("Justification")
            .kind(InputKind::Textarea)
            .value(value("request[justification]"));
        let lines = self
            .lines
            .view(&self.form, |field, _, control| match field.name {
                "quantity" | "estimated_unit_price" => control.attr("inputmode", "decimal"),
                _ => control,
            })?;

        let (company, files) = create.unwrap_or((Html::EMPTY, Html::EMPTY));
        let (title, submit_event) = match self.number {
            Some(n) => (format!("Edit purchase request #{n}"), "update_request"),
            None => ("New purchase request".to_owned(), "save_request"),
        };
        render(&Modal {
            title,
            submit_event,
            flash: flash.map(),
            company,
            header_fields,
            justification,
            custom: self.custom_controls.clone(),
            lines,
            files,
        })
    }
}
