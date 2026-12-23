//! Receipt action controls, confirmation dialog, and registered `EMBEDS`
//! header and footer panels for `/supply-chain/receipts/{id}`.
use super::{label, render, RecordPanel};
use crate::{Receipt, ReceiptKind, ReceiptStatus};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::contributions::Viewer;
use bilibi_tenancy::Scope;
use bilibi_ui::{page::PanelSpec, Button, ButtonVariant, ConfirmDialog, Field, Html, InputKind};
use std::collections::HashMap;

pub(super) const HEADER_ACTION_SLOT: &str = "record.receiving_receipt.actions";
pub(super) const NEED_RECEIVE: &str = "Posting accepted quantities needs permission to receive purchase orders. Ask your administrator.";
pub(super) const NEED_RECEIVE_REVERSE: &str = "Reversing accepted quantities needs permission to receive purchase orders. Ask your administrator.";

#[derive(Template)]
#[template(path = "receipt_actions.html")]
struct Actions {
    post: Html,
    forms: Vec<ActionForm>,
    final_status: Option<String>,
    forbidden: bool,
    post_note: Option<&'static str>,
    reverse_note: Option<&'static str>,
}

struct ActionForm {
    id: &'static str,
    action: Field,
    reason: Field,
    button: Html,
}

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

pub(super) fn action_allowed(r: &Receipt, action: Action) -> bool {
    match action {
        Action::Post | Action::Cancel => r.status == ReceiptStatus::Draft,
        Action::Reverse => reversible(r),
    }
}

/// A posted original that no reversal has taken back yet.
pub(super) fn reversible(r: &Receipt) -> bool {
    r.status == ReceiptStatus::Posted
        && r.kind == ReceiptKind::Receipt
        && r.reversed_by_receipt_id.is_none()
}

/// Posting or reversing accepted quantity changes the purchase order, so it
/// needs `orders.receive` as well as `post-receipt`.
pub(super) fn accepts_quantity(receipt: &Receipt) -> bool {
    receipt
        .lines
        .iter()
        .any(|line| line.received_quantity > rust_decimal::Decimal::ZERO)
}

pub(super) fn render_actions(
    r: &Receipt,
    can_manage: bool,
    can_post: bool,
    can_receive: bool,
    cancel_reason: &str,
    reverse_reason: &str,
) -> Result<Html> {
    let reversible = reversible(r);
    let draft = r.status == ReceiptStatus::Draft;
    let accepts = accepts_quantity(r);
    let post_needs_receive = draft && accepts && !can_receive;
    let reverse_needs_receive = reversible && accepts && !can_receive;
    let mut forms = vec![];
    let mut add = |id: &'static str, label: &str, action: Action, reason_label: &str| {
        let mut reason = Field::named("reason")
            .id(format!("{id}-reason"))
            .aria_label(reason_label)
            .placeholder("Reason")
            .required()
            .attr("maxlength", "500")
            .wrapper_class("w-48");
        let saved_reason = match action {
            Action::Cancel => cancel_reason,
            Action::Reverse => reverse_reason,
            Action::Post => "",
        };
        if !saved_reason.is_empty() {
            reason = reason.value(saved_reason);
        }
        forms.push(ActionForm {
            id,
            action: Field::named("action")
                .id(format!("{id}-action"))
                .kind(InputKind::Hidden)
                .value(action.key()),
            reason,
            button: render(&Button {
                button_type: "submit",
                variant: ButtonVariant::Danger,
                body: Html::text(label),
                ..Button::default()
            })?,
        });
        Ok::<_, Error>(())
    };
    if can_manage && draft {
        add(
            "receipt-cancel",
            "Cancel receipt",
            Action::Cancel,
            "Cancellation reason",
        )?;
    }
    if can_post && reversible && !reverse_needs_receive {
        add(
            "receipt-reverse",
            "Reverse receipt",
            Action::Reverse,
            "Reversal reason",
        )?;
    }
    let post = if can_post && draft && !post_needs_receive {
        render(&Button {
            id: "receipt-post",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "transition",
            name: "action",
            value: Action::Post.key(),
            body: Html::text("Post receipt"),
            ..Button::default()
        })?
    } else {
        Html::EMPTY
    };
    let post_note = (can_post && post_needs_receive).then_some(NEED_RECEIVE);
    let reverse_note = (can_post && reverse_needs_receive).then_some(NEED_RECEIVE_REVERSE);
    let finished =
        r.status == ReceiptStatus::Cancelled || (r.status == ReceiptStatus::Posted && !reversible);
    render(&Actions {
        post,
        forms,
        final_status: finished.then(|| {
            if r.reversed_by_receipt_id.is_some() {
                "reversed".into()
            } else {
                label(r.status.as_str()).to_lowercase()
            }
        }),
        forbidden: !can_manage && !can_post && (draft || reversible),
        post_note,
        reverse_note,
    })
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
