//! Shared detail-page action bar and cancel-reason confirmation dialog for
//! picking lists and packing lists.
use super::{label, render};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{Field, FlashMap, Html, InputKind};

#[derive(Template)]
#[template(path = "record_actions.html")]
struct Actions {
    buttons: Vec<Html>,
    final_note: Option<String>,
    forbidden_note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CancelDraft {
    pub revision: i32,
    pub reason: String,
    pub error: Option<String>,
}

impl CancelDraft {
    pub(super) fn new(revision: i32) -> Self {
        Self {
            revision,
            reason: String::new(),
            error: None,
        }
    }

    pub(super) fn validate(&mut self, submitted: &str) -> Option<String> {
        let trimmed = submitted.trim();
        self.reason = trimmed.to_owned();
        if trimmed.is_empty() {
            self.error = Some("Enter a cancellation reason.".into());
            return None;
        }
        if trimmed.chars().count() > 500 {
            self.error = Some("Keep the reason to 500 characters.".into());
            return None;
        }
        self.error = None;
        Some(trimmed.to_owned())
    }
}

#[derive(Template)]
#[template(path = "cancel_dialog.html")]
struct CancelDialog<'a> {
    id: &'a str,
    cancel_btn_id: String,
    confirm_btn_id: String,
    form_id: &'a str,
    consequence: &'a str,
    detail: &'a str,
    confirm: &'a str,
    working: &'a str,
    confirm_event: &'a str,
    cancel_event: &'a str,
    reason: Field,
    flash: FlashMap<'a>,
}

pub(super) struct CancelDialogSpec<'a> {
    pub id: &'a str,
    pub form_id: &'a str,
    pub reason_id: &'a str,
    pub consequence: &'a str,
    pub detail: &'a str,
    pub confirm: &'a str,
    pub working: &'a str,
    pub confirm_event: &'a str,
    pub cancel_event: &'a str,
}

pub(super) fn render_cancel_dialog(
    spec: CancelDialogSpec<'_>,
    draft: &CancelDraft,
    flash: FlashMap<'_>,
) -> Result<Html> {
    let mut reason = Field::named("reason")
        .id(spec.reason_id)
        .label("Cancellation reason")
        .kind(InputKind::Textarea)
        .value(&draft.reason)
        .required()
        .attr("maxlength", "500")
        .wrapper_class("mb-0");
    reason.attrs.autofocus = true;
    if let Some(error) = &draft.error {
        reason.errors.push(error.clone());
    }
    render(&CancelDialog {
        id: spec.id,
        cancel_btn_id: format!("{}-cancel", spec.id),
        confirm_btn_id: format!("{}-confirm", spec.id),
        form_id: spec.form_id,
        consequence: spec.consequence,
        detail: spec.detail,
        confirm: spec.confirm,
        working: spec.working,
        confirm_event: spec.confirm_event,
        cancel_event: spec.cancel_event,
        reason,
        flash,
    })
}

pub(super) fn render_record_actions(
    buttons: Vec<Html>,
    is_terminal: bool,
    status_str: &str,
    record_label: &str,
    forbidden_action: &str,
) -> Result<Html> {
    let final_note = is_terminal.then(|| {
        format!(
            "This {record_label} is {}.",
            label(status_str).to_lowercase()
        )
    });
    let forbidden_note =
        (!is_terminal && buttons.is_empty()).then(|| bilibi_ui::forbidden(forbidden_action));
    render(&Actions {
        buttons,
        final_note,
        forbidden_note,
    })
}
