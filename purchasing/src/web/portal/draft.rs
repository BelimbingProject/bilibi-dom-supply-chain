//! Keep the submitted text and its feedback together until this form succeeds.
use super::{posted, render};
use crate::{DeliveryChanges, FieldError, NewDeliveryLine};
use bilibi_database::{Error, Result};
use bilibi_ui::{Field, Html, InputKind};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Draft {
    values: Value,
    errors: HashMap<String, Vec<String>>,
}

impl Draft {
    pub fn posted(payload: &Value) -> Self {
        Self {
            values: payload.clone(),
            ..Self::default()
        }
    }

    pub fn value(&self, key: &str, fallback: &str) -> String {
        self.values
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_owned()
    }

    pub fn errors(&self, key: &str) -> Vec<String> {
        self.errors.get(key).cloned().unwrap_or_default()
    }

    pub fn refused(&mut self, errors: Vec<FieldError>) {
        // The owner numbers only nonblank inputs, in the exact order sent.
        let lines = self.lines();
        for error in errors {
            let key = error
                .line
                .and_then(|n| n.checked_sub(1))
                .and_then(|index| lines.get(index))
                .map(|line| format!("line[{}]", line.order_line_id))
                .unwrap_or_else(|| error.field.to_owned());
            self.errors.entry(key).or_default().push(error.message);
        }
    }

    pub fn lines(&self) -> Vec<NewDeliveryLine> {
        self.values
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| {
                let id = key.strip_prefix("line[")?.strip_suffix(']')?.parse().ok()?;
                let quantity = value.as_str()?.trim();
                (!quantity.is_empty()).then(|| NewDeliveryLine {
                    order_line_id: id,
                    quantity: quantity.to_owned(),
                })
            })
            .collect()
    }

    pub fn version(payload: &Value) -> Result<i64> {
        posted(payload, "version")
            .parse()
            .map_err(|_| Error::Invalid)
    }

    pub fn version_field(&self, id: &str, version: i64) -> Result<Html> {
        render(
            &Field::named("version")
                .id(id)
                .kind(InputKind::Hidden)
                .value(self.value("version", &version.to_string())),
        )
    }

    pub fn changes(&self) -> DeliveryChanges {
        DeliveryChanges {
            reference: Some(posted(&self.values, "delivery_order_number")),
            expected_on: Some(posted(&self.values, "expected_on")),
            notes: Some(posted(&self.values, "notes")),
            lines: Some(self.lines()),
            ..DeliveryChanges::default()
        }
    }

    pub fn quantity(
        &self,
        id: i64,
        number: impl std::fmt::Display,
        description: &str,
        unit: &str,
        open: Decimal,
        value: &str,
    ) -> Result<Html> {
        let key = format!("line[{id}]");
        render(
            &Field::named(&key)
                .id(format!("notice-line-{id}"))
                .label(format!("Quantity to deliver ({unit}) · {description}"))
                .hint(format!(
                    "Line {number}. Open quantity {} {unit}",
                    bilibi_locale::quantity(open)
                ))
                .value(self.value(&key, value))
                .errors(self.errors(&key)),
        )
    }

    pub fn header(&self, notice: Option<&crate::DeliveryNotice>) -> Result<Html> {
        let mut fields = Html::EMPTY;
        for (key, id, label, hint, value, kind) in [
            (
                "delivery_order_number",
                "notice-reference",
                "Delivery order number",
                "The number on your delivery order. Needed to submit.",
                notice.and_then(|n| n.reference.as_deref()),
                InputKind::Text,
            ),
            (
                "expected_on",
                "notice-expected",
                "Expected on",
                "",
                notice.and_then(|n| n.expected_on.as_deref()),
                InputKind::Date,
            ),
            (
                "notes",
                "notice-notes",
                "Notes",
                "",
                notice.and_then(|n| n.notes.as_deref()),
                InputKind::Text,
            ),
        ] {
            let mut field = Field::named(key)
                .id(id)
                .label(label)
                .kind(kind)
                .value(self.value(key, value.unwrap_or_default()))
                .errors(self.errors(key));
            if !hint.is_empty() {
                field = field.hint(hint);
            }
            fields.push(&render(&field)?);
        }
        Ok(fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skipped_line_does_not_move_the_error_or_erase_an_edit() {
        let mut draft = Draft::posted(&serde_json::json!({
            "line[12]": " ", "line[27]": "51", "expected_on": "2028-02-29",
        }));
        let changes = draft.changes();
        assert_eq!(changes.expected_on.as_deref(), Some("2028-02-29"));
        assert_eq!(changes.lines.unwrap()[0].order_line_id, 27);
        draft.refused(vec![FieldError {
            field: "quantity",
            line: Some(1),
            message: "exceeds the open quantity".into(),
        }]);
        assert!(draft.errors("line[12]").is_empty());
        assert_eq!(draft.errors("line[27]"), ["exceeds the open quantity"]);
        assert_eq!(draft.value("line[27]", "30"), "51");
    }
}
