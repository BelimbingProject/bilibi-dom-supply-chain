//! Shared attachments card for goods receipt detail pages.
use super::render;
use crate::files::{FileReadState, MAX_FILES};
use crate::ReceiptFile;
use askama::Template;
use bilibi_agent_api::ContractFileRef;
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    ActionLink, Button, ButtonVariant, Card, Cluster, Form, Html, SectionHeading, UploadSpec,
    Uploads,
};
use serde_json::json;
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

pub(crate) async fn attach(
    db: &mut Db,
    core: &super::Core,
    scope: &Scope,
    credential: &str,
    company: i64,
    receipt_id: i64,
    uploads: &mut Uploads,
    flash: &mut super::Flash,
) -> Result<bool> {
    let count = uploads.ready(UPLOAD_FILES).len();
    if count == 0 {
        flash.error("Choose a photo or file first.");
        return Ok(false);
    }
    let outcome = {
        let ready = uploads.ready(UPLOAD_FILES);
        let refs: Vec<ContractFileRef<'_>> = ready.iter().copied().map(Into::into).collect();
        super::calls::submit_with_files(
            db,
            core,
            scope,
            credential,
            "attach_files",
            crate::agent::ATTACH_FILES,
            json!({"company_id": company, "receipt_id": receipt_id}),
            &refs,
        )
        .await?
    };
    match outcome {
        Ok(_) => {
            let _ = uploads.consume(UPLOAD_FILES);
            flash.success(if count == 1 {
                "1 file attached.".into()
            } else {
                format!("{count} files attached.")
            });
            Ok(true)
        }
        Err(message) => {
            flash.error(message);
            Ok(false)
        }
    }
}

pub(crate) fn card(
    prefix: &str,
    files: &[ReceiptFile],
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
