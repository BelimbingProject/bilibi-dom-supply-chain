//! The line editor of a draft purchase order or purchase request dialog: the
//! rows drawn from the server-kept draft (`line_draft.rs`), the Add, Remove
//! and Paste events that change it, and the sentence for a refused save.
//!
//! One kind per dialog ([`LineKind`]) says its form name, its inputs and its
//! events; this file is the only place the editor's behaviour lives, so a
//! dialog cannot drift from the other. The page keeps the typed values in its
//! own form map (raised by the form's change event) and hands that map in.
use super::line_draft::{self, LineDraft, MAX_LINES};
use super::render;
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{Field, Html, IconButton, InputKind};
use std::collections::{BTreeMap, HashMap};

/// How a line input is rendered and validated on spreadsheet paste.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FieldKind {
    Text,
    Choice,
    Date,
}

/// One input of a line.
pub(super) struct LineField {
    pub(super) name: &'static str,
    pub(super) title: &'static str,
    /// The words after "Line N" in the input's accessible name, and the name of
    /// the pasted column.
    pub(super) aria: &'static str,
    pub(super) kind: FieldKind,
}

/// What differs between the dialogs that use the editor.
pub(super) struct LineKind {
    /// The form name: the prefix of every posted name, `order[lines][3][unit]`.
    pub(super) form: &'static str,
    /// The record, for the sentence that says the draft is full.
    pub(super) noun: &'static str,
    /// The inputs of a line, in the order of the dialog and of a pasted row.
    pub(super) fields: &'static [LineField],
    pub(super) add_event: &'static str,
    pub(super) remove_event: &'static str,
    pub(super) paste_event: &'static str,
}

/// One row of the draft's lines: its stable identity, its inputs and the
/// button that removes it (none while it is the only row).
pub(super) struct DraftLine {
    pub(super) id: String,
    pub(super) heading_id: String,
    pub(super) heading: String,
    pub(super) fields: Vec<Field>,
    pub(super) remove: Html,
}

#[derive(Template)]
#[template(path = "line_editor.html")]
pub(super) struct LineEditorView {
    paste_id: String,
    paste: Field,
    paste_event: &'static str,
    lines_id: String,
    lines: Vec<DraftLine>,
    add_id: String,
    add_event: &'static str,
}

pub(super) struct LineEditor {
    kind: &'static LineKind,
    draft: LineDraft,
}

impl LineEditor {
    pub(super) fn new(kind: &'static LineKind) -> Self {
        Self {
            kind,
            draft: LineDraft::default(),
        }
    }

    /// Replaces the draft rows with `count` existing lines (or one blank row
    /// when `count` is zero) and copies each line's field values into `form`.
    pub(super) fn load(
        &mut self,
        form: &mut HashMap<String, String>,
        count: usize,
        mut fill: impl FnMut(usize, &mut dyn FnMut(&str, String)),
    ) {
        self.draft = LineDraft::with_rows(count);
        let prefix = format!("{}[lines][", self.kind.form);
        form.retain(|key, _| !key.starts_with(&prefix));
        for (index, &row) in self.draft.rows().iter().enumerate().take(count) {
            fill(index, &mut |field, value| {
                form.insert(self.name(row, field), value);
            });
        }
    }

    pub(super) fn name(&self, row: u32, field: &str) -> String {
        line_draft::name(self.kind.form, row, field)
    }

    pub(super) fn value(&self, form: &HashMap<String, String>, row: u32, field: &str) -> String {
        form.get(&self.name(row, field))
            .cloned()
            .unwrap_or_default()
    }

    /// Keeps only the typed values of rows the draft still has.
    pub(super) fn keep_known(&self, form: &mut HashMap<String, String>) {
        line_draft::keep_known(form, self.kind.form, &self.draft);
    }

    /// The sentence for a draft that cannot take another line.
    pub(super) fn full(&self) -> String {
        // TODO(copy): no existing sentence for a draft that holds the most lines.
        format!(
            "A {} holds at most {MAX_LINES} lines here. Save this one as a draft and raise another for the rest.",
            self.kind.noun
        )
    }

    /// Adds an empty row after the others, or says the draft is full.
    pub(super) fn add(&mut self) -> std::result::Result<(), String> {
        self.draft.add().map(|_| ()).ok_or_else(|| self.full())
    }

    /// A row with nothing entered in any of its inputs is not a line.
    fn blank(&self, form: &HashMap<String, String>, row: u32) -> bool {
        self.kind
            .fields
            .iter()
            .all(|field| self.value(form, row, field.name).trim().is_empty())
    }

    fn blank_rows(&self, form: &HashMap<String, String>) -> Vec<u32> {
        self.draft
            .rows()
            .iter()
            .copied()
            .filter(|row| self.blank(form, *row))
            .collect()
    }

    /// Takes a row out and its typed values with it. The only row is cleared
    /// instead, because a draft with no row has nothing to type into.
    pub(super) fn remove(&mut self, form: &mut HashMap<String, String>, row: u32) {
        if !self.draft.contains(row) {
            return;
        }
        if !self.draft.remove(row) {
            let prefix = format!("{}[lines][{row}][", self.kind.form);
            form.retain(|key, _| !key.starts_with(&prefix));
        }
        self.keep_known(form);
    }

    /// Drops the rows with nothing in them and hands the rest to `line`, one
    /// call per row with a reader of that row's inputs. Dropping them first
    /// keeps "Line N" in a refusal the same N the page shows. The draft is
    /// never left without a row.
    pub(super) fn take<T>(
        &mut self,
        form: &HashMap<String, String>,
        line: impl Fn(&dyn Fn(&str) -> String) -> T,
    ) -> Vec<T> {
        let blank = self.blank_rows(form);
        self.draft.drop_blank(|row| blank.contains(&row));
        let lines = self
            .draft
            .rows()
            .iter()
            .map(|&row| line(&|field| self.value(form, row, field)))
            .collect();
        if self.draft.rows().is_empty() {
            self.draft.add();
        }
        lines
    }

    /// Adds the rows pasted from a spreadsheet after the lines already typed.
    /// A refusal leaves the draft and the pasted text as they were. `choice`
    /// turns a pasted cell of a choice input into its posted value, or says
    /// why it cannot, given the cell and the 1-based pasted row.
    pub(super) fn paste(
        &mut self,
        form: &mut HashMap<String, String>,
        choice: impl Fn(&str, &str, usize) -> std::result::Result<String, String>,
    ) -> std::result::Result<(), String> {
        let columns = self.kind.fields.len();
        let sheet = line_draft::parse_paste(
            form.get(&format!("{}[paste]", self.kind.form))
                .map_or("", String::as_str),
        );
        if sheet.is_empty() {
            return Err("There are no rows to add. Paste at least one row from a spreadsheet, then choose Add pasted lines.".to_owned());
        }
        let mut values = Vec::with_capacity(sheet.len());
        for (index, cells) in sheet.iter().enumerate() {
            if cells.len() > columns {
                return Err(format!(
                    "Pasted row {} has {} columns, so nothing was added. Remove the extra columns to leave at most {columns}: {}.",
                    index + 1,
                    cells.len(),
                    words(self.kind.fields.iter().map(|field| field.aria)),
                ));
            }
            let mut row = cells.clone();
            for (cell, field) in row.iter_mut().zip(self.kind.fields) {
                if cell.is_empty() {
                    continue;
                }
                match field.kind {
                    FieldKind::Text => {}
                    FieldKind::Choice => {
                        *cell = choice(field.name, cell, index + 1)?;
                    }
                    FieldKind::Date => {
                        *cell = crate::validate::date(field.name, cell)
                            .map_err(|_| {
                                format!(
                                    "{} {cell} on pasted row {} is not a valid date, so nothing was added. Use YYYY-MM-DD or leave it blank.",
                                    field.title,
                                    index + 1,
                                )
                            })?
                            .unwrap_or_default();
                    }
                }
            }
            values.push(row);
        }
        let blank = self.blank_rows(form);
        if self.draft.rows().len() - blank.len() + values.len() > MAX_LINES {
            return Err(self.full());
        }
        self.draft.drop_blank(|row| blank.contains(&row));
        for cells in values {
            if let Some(row) = self.draft.add() {
                for (field, cell) in self.kind.fields.iter().zip(cells) {
                    form.insert(self.name(row, field.name), cell);
                }
            }
        }
        form.remove(&format!("{}[paste]", self.kind.form));
        self.keep_known(form);
        Ok(())
    }

    /// The editor, drawn from the typed values. `refine` adds what only the
    /// dialog knows about an input (a hint, its choices) to the plain control
    /// of that input in that row.
    pub(super) fn view(
        &self,
        form: &HashMap<String, String>,
        mut refine: impl FnMut(&LineField, u32, Field) -> Field,
    ) -> Result<Html> {
        let name = self.kind.form;
        let crowded = self.draft.rows().len() > 1;
        let mut lines = Vec::with_capacity(self.draft.rows().len());
        for (position, &row) in self.draft.rows().iter().enumerate() {
            let number = position + 1;
            let fields = self
                .kind
                .fields
                .iter()
                .map(|field| {
                    let control = Field::named(self.name(row, field.name))
                        .id(format!("{name}_lines_{row}_{}", field.name))
                        .label(field.title)
                        .aria_label(format!("Line {number} {}", field.aria))
                        .value(self.value(form, row, field.name));
                    let control = match field.kind {
                        FieldKind::Date => control.kind(InputKind::Date),
                        FieldKind::Text | FieldKind::Choice => control,
                    };
                    refine(field, row, control)
                })
                .collect();
            let remove = if crowded {
                render(&IconButton {
                    id: &format!("{name}-line-{row}-remove"),
                    event: self.kind.remove_event,
                    name: "line",
                    value: &row.to_string(),
                    aria_label: &format!("Remove line {number}"),
                    ..IconButton::delete("Remove line")
                })?
            } else {
                Html::EMPTY
            };
            lines.push(DraftLine {
                id: format!("{name}-line-{row}"),
                heading_id: format!("{name}-form-line-{row}"),
                heading: format!("Line {number}"),
                fields,
                remove,
            });
        }
        let date_hint = if self
            .kind
            .fields
            .iter()
            .any(|field| field.kind == FieldKind::Date)
        {
            " Dates use YYYY-MM-DD."
        } else {
            ""
        };
        let paste = Field::in_form(name, "paste")
            .label("Pasted lines")
            .kind(InputKind::Textarea)
            .hint(format!(
                "One line per row, cells separated by tabs as a spreadsheet copies them: {}.{date_hint}",
                self.kind
                    .fields
                    .iter()
                    .map(|field| field.aria)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .value(
                form.get(&format!("{name}[paste]"))
                    .cloned()
                    .unwrap_or_default(),
            );
        render(&LineEditorView {
            paste_id: format!("{name}-paste"),
            paste,
            paste_event: self.kind.paste_event,
            lines_id: format!("{name}-form-lines"),
            lines,
            add_id: format!("add-{name}-line"),
            add_event: self.kind.add_event,
        })
    }
}

/// "a, b and c".
fn words<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<&str> = items.collect();
    match items.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_owned(),
        None => String::new(),
    }
}

/// The sentence for a refused save. Line errors name the 1-based line the
/// dialog shows, in line order. Keep record-level refusals verbatim.
pub(super) fn refusal_text(fields: &BTreeMap<String, Vec<String>>) -> String {
    let mut header = Vec::new();
    let mut numbered: Vec<(usize, String)> = Vec::new();
    for (field, messages) in fields {
        if field == "record" {
            continue;
        }
        if let Some((number, name)) = field
            .strip_prefix("lines.")
            .and_then(|rest| rest.split_once('.'))
            .and_then(|(index, name)| Some((index.parse::<usize>().ok()?.checked_add(1)?, name)))
        {
            for message in messages {
                numbered.push((
                    number,
                    crate::validate::field_message(name, Some(number), message),
                ));
            }
        } else {
            for message in messages {
                header.push(crate::validate::field_message(field, None, message));
            }
        }
    }
    if header.is_empty() && numbered.is_empty() {
        return fields
            .get("record")
            .filter(|messages| !messages.is_empty())
            .map_or_else(
                || "Check the values entered.".to_owned(),
                |messages| messages.join(" "),
            );
    }
    numbered.sort_by_key(|(number, _)| *number);
    header.extend(numbered.into_iter().map(|(_, text)| text));
    header.join(" ")
}

#[test]
fn refusal_uses_form_labels_and_numeric_line_order() {
    let fields = BTreeMap::from([
        ("supplier_id".into(), vec![crate::validate::BLANK.into()]),
        ("lines.10.unit_price".into(), vec!["is too large".into()]),
        (
            "lines.1.external_item_ref".into(),
            vec!["can have at most 100 characters".into()],
        ),
        ("record".into(), vec!["Already summarised.".into()]),
    ]);
    assert_eq!(
        refusal_text(&fields),
        "Supplier is required. Line 2: Item reference can have at most 100 characters. Line 11: Unit price is too large."
    );
}
