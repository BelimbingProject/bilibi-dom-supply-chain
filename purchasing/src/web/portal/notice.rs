//! The supplier's page for one delivery notice: the draft it edits and
//! submits, then how much of each item has arrived. Submit asks for the
//! delivery order number and, when the delivery note is not attached yet,
//! for a confirmation; a missing paper can follow until the goods are
//! received.
use super::{delivery_badge, posted, render, t, Draft, PortalPage};
use crate::{DeliveryDocumentKind, DeliveryStatus, PortalScope};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{
    Button, ButtonVariant, Card, ConfirmDialog, EmptyState, Fact, Facts, FlexRow, Form, Header,
    Html,
};
use serde_json::Value;

impl PortalPage {
    /// The supplier may still change the draft.
    fn editing(&self) -> bool {
        self.can_manage
            && self
                .notice
                .as_ref()
                .is_some_and(|n| n.status == DeliveryStatus::Draft)
    }

    /// The notice still takes a document from this supplier.
    pub(super) fn can_upload(&self) -> bool {
        self.can_manage
            && self.notice.as_ref().is_some_and(|notice| {
                DeliveryDocumentKind::ALL
                    .into_iter()
                    .any(|kind| notice.takes_document(kind))
            })
    }

    pub(super) async fn notice_event(
        &mut self,
        db: &mut Db,
        portal: &PortalScope,
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        match kind {
            "save_notice" => {
                self.pending_submit = None;
                let submitting = posted(payload, "action") == "submit";
                // The number is asked for first; the paper may follow, so a
                // submission without the delivery note is confirmed.
                if submitting
                    && !posted(payload, "delivery_order_number").trim().is_empty()
                    && self
                        .notice
                        .as_ref()
                        .is_some_and(|n| !n.has_document(DeliveryDocumentKind::DeliveryNote))
                {
                    self.form = Draft::posted(payload);
                    // An earlier refusal's message no longer describes these values.
                    self.flash.0 = None;
                    self.pending_submit = Some(payload.clone());
                    return Ok(());
                }
                self.save(db, portal, payload, submitting).await
            }
            "confirm_submit" => match self.pending_submit.take() {
                Some(payload) => self.save(db, portal, &payload, true).await,
                None => Ok(()),
            },
            "dismiss_submit" => {
                self.pending_submit = None;
                Ok(())
            }
            "cancel_notice" => {
                let out = self
                    .purchasing
                    .portal_cancel_notice(db, portal, self.id)
                    .await?;
                self.report(out, "cancelled");
                Ok(())
            }
            "upload_document" => {
                let document = DeliveryDocumentKind::parse(&posted(payload, "document_kind"))
                    .ok_or(Error::Invalid)?;
                let Some(file) = self.uploads.consume(document.as_str()).into_iter().next() else {
                    self.flash.error("Choose a PDF first.");
                    return Ok(());
                };
                match self
                    .purchasing
                    .portal_upload_notice_document(
                        db,
                        portal,
                        self.id,
                        document,
                        bilibi_media::Upload {
                            filename: file.name,
                            bytes: file.bytes,
                        },
                    )
                    .await
                {
                    Ok(out) => Self::feedback(&mut self.flash, &mut Draft::default(), out, "saved"),
                    Err(Error::Refused(message)) => self.flash.error(message),
                    Err(error) => return Err(error),
                }
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }

    async fn save(
        &mut self,
        db: &mut Db,
        portal: &PortalScope,
        payload: &Value,
        submitting: bool,
    ) -> Result<()> {
        self.form = Draft::posted(payload);
        let changes = crate::DeliveryChanges {
            expected_version: Some(Draft::version(payload)?),
            ..self.form.changes()
        };
        let outcome = if submitting {
            self.purchasing
                .portal_submit_notice(db, portal, self.id, &changes)
                .await?
        } else {
            self.purchasing
                .portal_update_notice(db, portal, self.id, &changes)
                .await?
        };
        self.report(outcome, if submitting { "submitted" } else { "saved" });
        Ok(())
    }

    pub(super) fn notice_view(&self) -> Result<Html> {
        let Some(notice) = &self.notice else {
            return render(&EmptyState::missing(
                "This delivery notice is not available.",
                "It may belong to another supplier, or the link is out of date.",
            ));
        };
        let editing = self.editing();
        let mut body = render(&Header {
            title: t(self.qualified(
                notice.company_id,
                format!("Delivery notice #{}", notice.notice_number),
            )),
            ..Header::default()
        })?;
        let mut facts = Facts {
            id: "portal-notice-facts",
            items: vec![
                Fact {
                    title: "Order",
                    id: "portal-notice-order",
                    value: t(format!("PO #{}", notice.order_number)),
                },
                Fact {
                    title: "Status",
                    id: "portal-notice-status",
                    value: delivery_badge(notice.status)?,
                },
                Fact {
                    title: "Forwarder",
                    id: "portal-notice-forwarder",
                    value: t(notice.forwarder_code.as_deref().unwrap_or("Not assigned")),
                },
            ],
        };
        if !editing {
            for (title, id, value) in [
                (
                    "Delivery order number",
                    "portal-notice-reference",
                    notice.reference.clone(),
                ),
                (
                    "Expected on",
                    "portal-notice-expected",
                    notice
                        .expected_on
                        .as_deref()
                        .map(|date| super::super::format_date(&DisplayContext::anonymous(), date)),
                ),
                ("Notes", "portal-notice-notes", notice.notes.clone()),
            ] {
                if let Some(value) = value {
                    facts.items.push(Fact {
                        title,
                        id,
                        value: t(value),
                    });
                }
            }
        }
        body.push(&render(&facts)?);
        if notice.status == DeliveryStatus::Draft {
            let rows = notice
                .lines
                .iter()
                .map(|line| {
                    FlexRow::new(line.id.to_string())
                        .slot("number", t(line.line_number.to_string()))
                        .slot("description", t(&line.description))
                        .slot("quantity", t(bilibi_locale::quantity(line.quantity)))
                        .slot("open", t(bilibi_locale::quantity(line.open)))
                        .slot("unit", t(&line.unit))
                })
                .collect::<Vec<_>>();
            body.push(&self.table_or_empty(
                "portal-notice-lines",
                "Delivery notice lines",
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    (
                        "quantity",
                        if editing {
                            "Saved quantity"
                        } else {
                            "Quantity"
                        },
                    ),
                    ("open", "Open"),
                    ("unit", "Unit"),
                ],
                rows,
                "No lines.",
            )?);
        } else {
            let rows = notice
                .lines
                .iter()
                .map(|line| {
                    Ok(FlexRow::new(line.id.to_string())
                        .slot("description", t(&line.description))
                        .slot(
                            "progress",
                            super::super::delivery_detail::progress(
                                line,
                                &format!("portal-notice-progress-{}", line.id),
                            )?,
                        )
                        .slot("number", t(line.line_number.to_string())))
                })
                .collect::<Result<Vec<_>>>()?;
            body.push(&self.table_or_empty(
                "portal-notice-progress",
                "Items on this notice",
                &[
                    ("description", "Item"),
                    ("progress", "Arrived"),
                    ("number", "Order line"),
                ],
                rows,
                "No lines.",
            )?);
        }
        let documents = super::super::delivery_documents::portal_card(
            notice,
            self.can_upload().then_some(&self.uploads),
        )?;
        if !editing {
            body.push(&documents);
            return Ok(body);
        }
        // The papers come before Submit, so the supplier meets them first.
        body.push(&documents);
        let mut form = Html::EMPTY;
        let mut actions = Html::EMPTY;
        if notice.order_open {
            form.push(&self.form.version_field("notice-version", notice.version)?);
            for line in &notice.lines {
                form.push(&self.form.quantity(
                    line.form_line_id,
                    line.line_number,
                    &line.description,
                    &line.unit,
                    line.open,
                    &line.quantity.normalize().to_string(),
                )?);
            }
            form.push(&self.form.header(Some(notice))?);
            actions.push(&render(&Button {
                id: "notice-save",
                button_type: "submit",
                body: t("Save draft"),
                ..Button::default()
            })?);
            actions.push(&render(&Button {
                id: "notice-submit",
                button_type: "submit",
                name: "action",
                value: "submit",
                variant: ButtonVariant::Primary,
                body: t("Submit"),
                ..Button::default()
            })?);
        }
        actions.push(&render(&Button {
            id: "notice-cancel",
            button_type: "button",
            variant: ButtonVariant::Danger,
            event: "cancel_notice",
            body: t("Cancel notice"),
            ..Button::default()
        })?);
        body.push(&render(&Card {
            id: "portal-notice-editor",
            body: render(&Form {
                id: "portal-notice-lines-form",
                event: "save_notice",
                body: form,
                actions,
                ..Form::default()
            })?,
            ..Card::default()
        })?);
        if self.pending_submit.is_some() {
            body.push(&render(&ConfirmDialog {
                id: "notice-submit-confirm",
                consequence: "Submit without the delivery note?",
                detail: "The delivery note PDF can still be added until every item on this notice has arrived.",
                confirm: "Submit without it",
                working: "Submitting…",
                confirm_event: "confirm_submit",
                cancel_event: "dismiss_submit",
            })?);
        }
        Ok(body)
    }
}
