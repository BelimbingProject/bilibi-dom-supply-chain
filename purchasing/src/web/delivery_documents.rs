//! Delivery document slots on the existing notice page and the private portal download.
use super::render;
use crate::{DeliveryDocumentKind, DeliveryNotice, PortalScope, Purchasing};
use bilibi_database::{Error, Result};
use bilibi_module_registry::contributions::{Access, Download as Route, DOWNLOADS};
use bilibi_module_registry::{Contribution, Provenance, Service};
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, DownloadService, FileBody};
use bilibi_ui::upload::Uploads;
use bilibi_ui::{Button, Card, Fact, Facts, Html};
use std::sync::Arc;
use tokio::io::AsyncReadExt;

const SERVICE: &str = "supply_chain/purchasing.portal_delivery_documents";

pub(crate) const DOWNLOAD_SERVICE: Service = Service {
    id: SERVICE,
    factory: |services| {
        Ok(Arc::new(DownloadService::<PortalScope, Error>(Arc::new(
            PortalDocuments(services.get(crate::SERVICE)?),
        ))))
    },
};

inventory::submit! {
    Contribution::new(DOWNLOADS, "supply_chain/purchasing.portal_delivery_document",
        Provenance { module: crate::MODULE, source: file!(), line: line!() },
        &Route {
            path: "/portal/supply-chain/notices/{id}/documents/{kind}",
            service: SERVICE,
            operation: "document",
            access: Access::Portal(crate::contributions::PORTAL_SUPPLIER_VIEW),
        })
}

struct PortalDocuments(Arc<Purchasing>);

impl Download<PortalScope, Error> for PortalDocuments {
    fn serve<'a>(&'a self, request: DownloadRequest<'a, PortalScope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            let id = request
                .path
                .get("id")
                .and_then(|id| id.parse().ok())
                .ok_or(Error::NotFound)?;
            let kind = request
                .path
                .get("kind")
                .and_then(|kind| DeliveryDocumentKind::parse(kind))
                .ok_or(Error::NotFound)?;
            let file = self
                .0
                .portal_open_notice_document(request.db, request.scope, id, kind)
                .await?;
            let delivery = file.delivery(true);
            let filename = file.filename.clone();
            let mut bytes = Vec::new();
            file.into_reader()
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| Error::Internal)?;
            Ok(FileBody::attachment(
                bytes,
                &delivery.content_type,
                &filename,
            ))
        })
    }
}

pub(super) fn download_link(kind: DeliveryDocumentKind, url: &str) -> Result<Html> {
    render(&Button {
        href: url,
        body: Html::text(&format!("Download {}", kind.label().to_lowercase())),
        ..Button::default()
    })
}

pub(super) fn portal_card(notice: &DeliveryNotice, uploads: Option<&Uploads>) -> Result<Html> {
    let mut facts = Facts {
        id: "portal-notice-documents",
        items: Vec::new(),
    };
    let late = uploads.is_some() && notice.status.awaits_goods();
    for kind in DeliveryDocumentKind::ALL {
        let key = kind.as_str();
        let has_document = notice.has_document(kind);
        let uploads = uploads.filter(|_| notice.takes_document(kind));
        let mut value = if has_document {
            download_link(
                kind,
                &format!("/portal/supply-chain/notices/{}/documents/{key}", notice.id),
            )?
        } else {
            Html::EMPTY
        };
        if let Some(uploads) = uploads {
            value.push(&render(
                &uploads
                    .input(key, format!("notice-upload-{key}"))
                    .label(kind.label()),
            )?);
            value.push(&render(&Button {
                id: &format!("notice-save-{key}"),
                button_type: "button",
                event: "upload_document",
                name: "document_kind",
                value: key,
                body: Html::text(if has_document {
                    "Replace PDF"
                } else {
                    "Upload PDF"
                }),
                ..Button::default()
            })?);
        } else if !has_document {
            value = Html::text("None");
        }
        facts.items.push(Fact {
            title: if uploads.is_some() { "" } else { kind.label() },
            id: key,
            value,
        });
    }
    let mut body = Html::EMPTY;
    if late {
        body.push(&render(&bilibi_ui::Alert {
            kind: bilibi_ui::StatusKind::Info,
            id: "portal-notice-late-documents",
            body: Html::text("A paper that was not ready can still be added until every item on this notice has arrived. An attached paper is kept as sent."),
            ..bilibi_ui::Alert::default()
        })?);
    }
    body.push(&render(&facts)?);
    render(&Card {
        id: "portal-notice-attachments",
        title: "Delivery documents",
        body,
        ..Card::default()
    })
}
