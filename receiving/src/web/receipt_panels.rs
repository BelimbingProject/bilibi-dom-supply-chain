//! Resolves registered `EMBEDS` header and footer panels for a Receiving receipt.
use super::{render, RecordPanel};
use crate::Receipt;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::contributions::Viewer;
use bilibi_tenancy::Scope;
use bilibi_ui::{page::PanelSpec, ConfirmDialog, Html};
use std::collections::HashMap;

pub(super) const HEADER_ACTION_SLOT: &str = "record.receiving_receipt.actions";

#[derive(Clone, Copy)]
pub(super) enum Action {
    Post,
    Cancel,
    Reverse,
}

impl Action {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "post" => Self::Post,
            "cancel" => Self::Cancel,
            "reverse" => Self::Reverse,
            _ => return None,
        })
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Cancel => "cancel",
            Self::Reverse => "reverse",
        }
    }

    /// Cancelling a draft is managing receipts; posting and reversing are
    /// posting them.
    pub(super) fn permitted(self, manage: bool, post: bool) -> bool {
        match self {
            Self::Cancel => manage,
            Self::Post | Self::Reverse => post,
        }
    }
}

pub(super) fn confirm_dialog(r: &Receipt, action: Action) -> Result<Html> {
    let n = r.receipt_number;
    let po = r.order_number;
    let (consequence, detail, confirm, working) = match action {
        Action::Post => (
            format!("Goods receipt {n} will be posted against PO {po}."),
            "Accepted quantities count as received on the order, and the receipt is fixed from then on. A mistake is corrected by a reversal. This cannot be undone.".to_owned(),
            "Post",
            "Posting…",
        ),
        Action::Cancel => (
            format!("Draft goods receipt {n} will be cancelled."),
            "The number and history stay, and the receipt is never posted. This cannot be undone.".to_owned(),
            "Cancel receipt",
            "Cancelling…",
        ),
        Action::Reverse => (
            format!("Goods receipt {n} will be reversed."),
            if r.opening {
                format!("A reversal receipt takes the accepted quantities back off PO {po}. Stock does not change. This cannot be undone.")
            } else {
                format!("A reversal receipt takes the accepted quantities back off PO {po}. The goods are received again with a new receipt. This cannot be undone.")
            },
            "Reverse",
            "Reversing…",
        ),
    };
    render(&ConfirmDialog {
        id: "receipt-confirm",
        consequence: &consequence,
        detail: &detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}

#[derive(Clone)]
pub(super) struct ReceiptPanel {
    pub(super) slot: &'static str,
    pub(super) spec: PanelSpec,
}

pub(super) async fn resolve_panels(
    db: &Db,
    scope: &Scope,
    available: &[RecordPanel],
    receipt: &Receipt,
) -> Result<Vec<ReceiptPanel>> {
    if available.is_empty() {
        return Ok(Vec::new());
    }
    let (held, is_operator, is_owner) = {
        let c = db.get().await?;
        let held = bilibi_authz::effective_capabilities(&**c, scope).await?;
        let is_operator = match bilibi_tenancy::prove_operator(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        let is_owner = match bilibi_tenancy::prove_owner(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        (held, is_operator, is_owner)
    };
    let viewer = Viewer {
        capabilities: &held,
        operator: is_operator,
        owner: is_owner,
    };
    Ok(available
        .iter()
        .filter(|panel| panel.access.admits(&viewer))
        .map(|panel| ReceiptPanel {
            slot: panel.slot,
            spec: PanelSpec {
                id: panel.id.clone(),
                embed: panel.embed.into(),
                path: [
                    ("id".into(), receipt.id.to_string()),
                    ("company_id".into(), receipt.company_id.to_string()),
                    ("kind".into(), receipt.kind.as_str().to_owned()),
                    ("status".into(), receipt.status.as_str().to_owned()),
                    ("panel".into(), panel.id.clone()),
                ]
                .into(),
                query: HashMap::new(),
            },
        })
        .collect())
}
