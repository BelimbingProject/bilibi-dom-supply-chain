//! Shared attachments card for purchase request detail pages.
use super::render;
use crate::request_files::{FileReadState, MAX_FILES};
use crate::RecordFile;
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    ActionLink, Button, ButtonVariant, Card, Cluster, Form, Html, SectionHeading, UploadSpec,
    Uploads,
};
use std::collections::HashMap;

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::stack(parts=parts) %}{% endcall %}"#,
    ext = "html"
)]
struct Stack {
    parts: Vec<Html>,
}

pub(crate) const UPLOAD_FILES: &str = "files";

pub(crate) fn uploads() -> Uploads {
    Uploads::new([
        UploadSpec::resumable(UPLOAD_FILES, bilibi_ui::upload::MAX_FILE_SIZE)
            .max_entries(MAX_FILES),
    ])
}

pub(crate) fn card(
    prefix: &str,
    files: &[RecordFile],
    states: &HashMap<String, FileReadState>,
    uploads: &Uploads,
    editable: bool,
) -> Result<Html> {
    if files.is_empty() && !editable {
        return Ok(Html::EMPTY);
    }
    let heading_id = format!("{prefix}-attachments-heading");
    let mut body = render(&SectionHeading {
        id: &heading_id,
        title: "Attachments",
        count: (!files.is_empty()).then_some(files.len()),
        ..SectionHeading::default()
    })?;
    let mut sections = Vec::new();
    if !files.is_empty() {
        let mut parts = Vec::with_capacity(files.len());
        for file in files {
            let state = states
                .get(&file.public_id)
                .copied()
                .unwrap_or(FileReadState::Unavailable);
            let item = match state {
                FileReadState::Readable => render(&ActionLink {
                    id: &format!("{prefix}-file-{}", file.public_id),
                    icon: "arrow-down-tray",
                    href: &format!("/media/attachments/{}", file.public_id),
                    title: &format!("Download {}", file.name),
                    body: Html::text(&file.name),
                    ..ActionLink::default()
                })?,
                FileReadState::Pending => Html::text(&format!("{} — Checking file…", file.name)),
                FileReadState::Unavailable => Html::text(&format!("{} — Unavailable", file.name)),
            };
            parts.push(item);
        }
        sections.push(render(&Cluster { parts })?);
    }
    if editable {
        let input_id = format!("{prefix}-attach-files");
        let has_ready = !uploads.ready(UPLOAD_FILES).is_empty();
        let file_input = uploads
            .input(UPLOAD_FILES, &input_id)
            .label("Add photos or files")
            .wrapper_class(if has_ready { "mb-3" } else { "mb-0" });
        let actions = if !has_ready {
            Html::EMPTY
        } else {
            render(&Button {
                id: &format!("{prefix}-attach-submit"),
                button_type: "submit",
                variant: ButtonVariant::Primary,
                working: "Attaching…",
                body: Html::text("Attach files"),
                ..Button::default()
            })?
        };
        sections.push(render(&Form {
            id: &format!("{prefix}-attach-form"),
            event: "attach_files",
            body: render(&file_input)?,
            actions,
            ..Form::default()
        })?);
    }
    body.push(&render(&Stack { parts: sections })?);
    render(&Card {
        id: &format!("{prefix}-attachments"),
        role: "region",
        labelledby: &heading_id,
        body,
        ..Card::default()
    })
}
