//! The rows of a draft document's line editor, kept on the server.
//!
//! A row has an identity that never changes while the dialog is open, so its
//! inputs keep their element ids (and the draft the person typed in them) when
//! an earlier row is removed; its position only decides the "Line N" label.
//! The page keeps the typed values in its own form map between events (the
//! Platform's repeating-rows pattern, `apps/base/ui/AGENTS.md` Live pages) and
//! raises plain button events for Add, Remove and Paste, so no script is
//! involved and a refused save keeps every input.
use std::collections::HashMap;

/// The most lines one draft holds. The event limit bounds the posted size; this
/// bounds the page the server draws on every change.
pub(super) const MAX_LINES: usize = 200;

#[derive(Debug)]
pub(super) struct LineDraft {
    rows: Vec<u32>,
    next: u32,
}

impl Default for LineDraft {
    /// A draft starts with one empty row.
    fn default() -> Self {
        Self {
            rows: vec![0],
            next: 1,
        }
    }
}

impl LineDraft {
    /// Starts with `count` rows (or one empty row when `count` is zero).
    pub(super) fn with_rows(count: usize) -> Self {
        if count == 0 {
            return Self::default();
        }
        let next = u32::try_from(count).unwrap_or(u32::MAX);
        Self {
            rows: (0..next).collect(),
            next,
        }
    }

    pub(super) fn rows(&self) -> &[u32] {
        &self.rows
    }

    pub(super) fn add(&mut self) -> Option<u32> {
        if self.rows.len() >= MAX_LINES {
            return None;
        }
        let row = self.next;
        self.next += 1;
        self.rows.push(row);
        Some(row)
    }

    /// Takes a row out. The last row stays, because a draft with no row has
    /// nothing to type into; its values are cleared by the caller.
    pub(super) fn remove(&mut self, row: u32) -> bool {
        let before = self.rows.len();
        if before > 1 {
            self.rows.retain(|&known| known != row);
        }
        self.rows.len() != before
    }

    pub(super) fn contains(&self, row: u32) -> bool {
        self.rows.contains(&row)
    }

    /// Drops every row for which `blank` is true. The caller then adds the rows
    /// it came for, so the draft never stays empty.
    pub(super) fn drop_blank(&mut self, mut blank: impl FnMut(u32) -> bool) {
        self.rows.retain(|&row| !blank(row));
    }
}

/// The posted name of one input of a row: `order[lines][3][quantity]`.
pub(super) fn name(form: &str, row: u32, field: &str) -> String {
    format!("{form}[lines][{row}][{field}]")
}

/// Keeps only the typed values of rows the draft still has.
pub(super) fn keep_known(values: &mut HashMap<String, String>, form: &str, draft: &LineDraft) {
    let prefix = format!("{form}[lines][");
    values.retain(|key, _| {
        key.strip_prefix(&prefix)
            .and_then(|rest| rest.split_once(']'))
            .and_then(|(row, _)| row.parse::<u32>().ok())
            .is_none_or(|row| draft.contains(row))
    });
}

/// Rows copied from a spreadsheet: one line per row, cells separated by tabs,
/// the order of the dialog's own columns. Blank lines are skipped.
pub(super) fn parse_paste(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .map(|line| {
            line.split('\t')
                .map(|cell| cell.trim().to_owned())
                .collect::<Vec<_>>()
        })
        .filter(|cells| cells.iter().any(|cell| !cell.is_empty()))
        .collect()
}
