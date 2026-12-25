//! What a reader may do to a purchase request, on the list's rows and on the
//! request's own page: submit, approve or reject, cancel, and order from an
//! approved one. Every write but the order waits for the confirmation
//! dialog, which acts on the action held here on the server.
use super::{capabilities_in, id, render, text, Core, Flash};
use crate::agent_operations::requests::{APPROVE, CANCEL, REJECT, SUBMIT};
use crate::{
    OrderFromRequest, Request, RequestStatus, Supplier, APPROVE_REQUESTS, MANAGE_ORDERS,
    MANAGE_REQUESTS,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Button, Choice, ConfirmDialog, Field, Html, InputKind};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

const GONE: &str = "That purchase request is no longer available.";

/// A write that waits for confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Submit,
    Approve,
    Reject,
    Cancel,
}

struct Pending {
    action: Action,
    request_id: i64,
    reason: String,
    revision: Option<String>,
}

/// The controls of one request: what its status allows the reader to do.
/// Each form is its fields in order, then its submit button. Approving and
/// rejecting are two forms, each with its reason, because the live
/// transport posts a form's values without the button that submitted it.
#[derive(Template)]
#[template(path = "request_actions.html")]
struct Controls {
    id: i64,
    page: bool,
    submit: Html,
    approve: Vec<Field>,
    reject: Vec<Field>,
    order: Vec<Field>,
    cancel: Vec<Field>,
}

#[derive(Default)]
pub(super) struct RequestActions {
    /// What the reader holds in each company that owns a shown request.
    grants: HashMap<i64, BTreeSet<&'static str>>,
    reader: i64,
    pending: Option<Pending>,
}
impl RequestActions {
    /// Takes the reader's capabilities as they are now in `companies`.
    pub(super) async fn grant(
        &mut self,
        db: &Db,
        scope: &Scope,
        companies: BTreeSet<i64>,
    ) -> Result<()> {
        self.reader = scope.user();
        self.grants.clear();
        for company in companies {
            let granted = capabilities_in(db, scope, company).await?;
            self.grants.insert(company, granted);
        }
        Ok(())
    }

    pub(super) fn holds(&self, company: i64, capability: &str) -> bool {
        self.grants
            .get(&company)
            .is_some_and(|granted| granted.contains(capability))
    }

    pub(super) fn dismiss(&mut self) {
        self.pending = None;
    }

    fn permitted(&self, kind: &str, company: i64) -> bool {
        let capability = match kind {
            "submit" | "cancel" => MANAGE_REQUESTS,
            "decide" => APPROVE_REQUESTS,
            "create_order" => MANAGE_ORDERS,
            _ => match self.pending.as_ref().map(|pending| pending.action) {
                None => return true,
                Some(Action::Submit | Action::Cancel) => MANAGE_REQUESTS,
                Some(Action::Approve | Action::Reject) => APPROVE_REQUESTS,
            },
        };
        self.holds(company, capability)
    }

    /// One posted control or the dialog's answer, for a request among
    /// `requests`, checked against the reader's capabilities in its company
    /// now. A drafted order answers its address and message.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn event(
        &mut self,
        db: &mut Db,
        core: &Core,
        scope: &Scope,
        credential: &str,
        payload: &Value,
        requests: &[Request],
        flash: &mut Flash,
    ) -> Result<Option<(String, String)>> {
        let kind = text(payload, "type");
        let request_id = if kind == "confirm" {
            let Some(pending) = &self.pending else {
                return Ok(None);
            };
            Some(pending.request_id)
        } else {
            id(payload, "request_id")
        };
        let Some(request) = find(requests, request_id) else {
            if kind == "confirm" {
                self.pending = None;
            }
            flash.error(GONE);
            return Ok(None);
        };
        self.grant(db, scope, BTreeSet::from([request.company_id]))
            .await?;
        if !self.permitted(kind, request.company_id) {
            flash.forbidden("work on purchase requests");
            return Ok(None);
        }
        let action = match kind {
            "submit" => Action::Submit,
            "cancel" => Action::Cancel,
            "decide" => match text(payload, "decision") {
                "approve" => Action::Approve,
                "reject" => Action::Reject,
                _ => return Err(Error::Invalid),
            },
            "create_order" => {
                return create_order(db, core, scope, credential, payload, request, flash).await
            }
            "confirm" => {
                if let Some(pending) = self.pending.take() {
                    run(db, core, scope, credential, pending, request, flash).await?;
                }
                return Ok(None);
            }
            _ => return Err(Error::Invalid),
        };
        self.pending = Some(Pending {
            action,
            request_id: request.id,
            reason: text(payload, "reason").to_owned(),
            revision: matches!(action, Action::Approve | Action::Reject)
                .then(|| crate::agent_operations::requests::revision(request)),
        });
        Ok(None)
    }

    /// `page` is the request's own page, which already links its approval.
    pub(super) fn controls(
        &self,
        request: &Request,
        suppliers: &[Supplier],
        page: bool,
    ) -> Result<Html> {
        use RequestStatus::{Approved, Draft, Submitted};
        let id = request.id;
        let status = request.status;
        let hidden = |form: &str, name: &str, value: String| {
            Field::named(name)
                .id(format!("{form}-{id}-{}", name.replace('_', "-")))
                .kind(InputKind::Hidden)
                .value(value)
        };
        let reason = |form: &str, label: &str, required: bool| {
            let mut field = Field::named("reason")
                .id(format!("{form}-{id}-reason"))
                .aria_label(label)
                .placeholder("Reason")
                .attr("maxlength", "500")
                .wrapper_class("w-40");
            if required {
                field = field.required();
            }
            field
        };
        let in_workflow = status == Submitted && request.approval_request_id.is_some();
        let can_manage = self.holds(request.company_id, MANAGE_REQUESTS);
        let can_approve = self.holds(request.company_id, APPROVE_REQUESTS);
        let can_order = self.holds(request.company_id, MANAGE_ORDERS);
        let submit = if can_manage && status == Draft {
            let value = id.to_string();
            render(&Button {
                id: &format!("request-submit-{id}"),
                button_type: "button",
                event: "submit",
                name: "request_id",
                value: &value,
                body: Html::text(if page {
                    "Submit for approval"
                } else {
                    "Submit"
                }),
                ..Button::default()
            })?
        } else if let Some(aid) = request
            .approval_request_id
            .filter(|_| status == Submitted && !page)
        {
            render(&Button {
                id: &format!("request-approval-{id}"),
                href: &format!("/workflow/approvals/{aid}"),
                body: Html::text("Open approval"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let own = request.submitted_by_user_id == Some(self.reader);
        let decision = |form: &str, decision: &str| {
            if can_approve && status == Submitted && !in_workflow && !own {
                vec![
                    hidden(form, "request_id", id.to_string()),
                    hidden(form, "decision", decision.to_owned()),
                    reason(form, "Reason", decision == "reject"),
                ]
            } else {
                Vec::new()
            }
        };
        let approve = decision("decide", "approve");
        let reject = decision("reject", "reject");
        let order = if can_order && status == Approved {
            vec![
                hidden("order-from", "request_id", id.to_string()),
                Field::named("supplier_id")
                    .id(format!("order-from-{id}-supplier"))
                    .required()
                    .kind(InputKind::Select)
                    .aria_label("Supplier")
                    .prompt("Supplier…")
                    .options(
                        suppliers
                            .iter()
                            .filter(|supplier| supplier.company_id == request.company_id)
                            .map(|supplier| Choice::new(&supplier.name, supplier.id.to_string()))
                            .collect(),
                    )
                    .wrapper_class("w-40"),
                Field::named("currency_code")
                    .id(format!("order-from-{id}-currency"))
                    .required()
                    .aria_label("Currency")
                    .placeholder("Currency")
                    .attr("maxlength", "3")
                    .wrapper_class("w-24"),
            ]
        } else {
            Vec::new()
        };
        let cancel = if can_manage && matches!(status, Draft | Submitted | Approved) && !in_workflow
        {
            vec![
                hidden("cancel", "request_id", id.to_string()),
                reason("cancel", "Cancellation reason", true),
            ]
        } else {
            Vec::new()
        };
        if submit.is_empty() && approve.is_empty() && order.is_empty() && cancel.is_empty() {
            return Ok(Html::EMPTY);
        }
        render(&Controls {
            id,
            page,
            submit,
            approve,
            reject,
            order,
            cancel,
        })
    }

    pub(super) fn dialog(&self, requests: &[Request]) -> Result<Html> {
        match &self.pending {
            Some(pending) => confirm_dialog(requests, pending.request_id, pending.action),
            None => Ok(Html::EMPTY),
        }
    }
}

fn find(requests: &[Request], id: Option<i64>) -> Option<&Request> {
    requests
        .iter()
        .find(|request| Some(request.id) == id && request.company_id > 0)
}

async fn create_order(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    payload: &Value,
    request: &Request,
    flash: &mut Flash,
) -> Result<Option<(String, String)>> {
    let order = OrderFromRequest {
        supplier_id: id(payload, "supplier_id"),
        currency_code: text(payload, "currency_code").to_owned(),
        ..OrderFromRequest::default()
    };
    match super::calls::submit(
        db,
        core,
        scope,
        credential,
        "create_order",
        crate::agent_operations::orders::CREATE_FROM_REQUEST,
        super::calls::from_request(request.company_id, request.id, &order),
    )
    .await?
    {
        Ok(saved) => Ok(Some((
            super::orders::address(saved.number("id")?),
            format!(
                "Purchase order {} drafted from the request.",
                saved.number("order_number")?
            ),
        ))),
        Err(message) => {
            flash.error(message);
            Ok(None)
        }
    }
}

/// Runs a confirmed action; the operation authorizes it for the scope's
/// actor and records who performed it.
async fn run(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    pending: Pending,
    request: &Request,
    flash: &mut Flash,
) -> Result<()> {
    let (contract, reason, message) = match pending.action {
        Action::Submit => (SUBMIT, None, "Request submitted for approval."),
        Action::Approve => (APPROVE, Some(pending.reason.as_str()), "Request approved."),
        Action::Reject => (REJECT, Some(pending.reason.as_str()), "Request rejected."),
        Action::Cancel => (CANCEL, Some(pending.reason.as_str()), "Request cancelled."),
    };
    let mut input = super::calls::action(request.company_id, "request_id", request.id, reason);
    if let Some(revision) = pending.revision {
        input["expected_revision"] = json!(revision);
    }
    match super::calls::submit(db, core, scope, credential, "confirm", contract, input).await? {
        Ok(_) => flash.success(message),
        Err(refusal) => flash.error(refusal),
    }
    Ok(())
}

fn confirm_dialog(requests: &[Request], request_id: i64, action: Action) -> Result<Html> {
    let subject = requests
        .iter()
        .find(|request| request.id == request_id)
        .map_or("This purchase request".to_owned(), |request| {
            format!("Purchase request {}", request.request_number)
        });
    let (consequence, detail, confirm, working) = match action {
        Action::Submit => (
            format!("{subject} will be submitted for approval."),
            "Its title and lines are fixed from then on; an approver decides it.",
            "Submit",
            "Submitting…",
        ),
        Action::Approve => (
            format!("{subject} will be approved."),
            "The decision is recorded with your name and cannot be undone.",
            "Approve",
            "Approving…",
        ),
        Action::Reject => (
            format!("{subject} will be rejected."),
            "The requester sees your reason. This cannot be undone.",
            "Reject",
            "Rejecting…",
        ),
        Action::Cancel => (
            format!("{subject} will be cancelled."),
            "It keeps its number and history. This cannot be undone.",
            "Cancel request",
            "Cancelling…",
        ),
    };
    render(&ConfirmDialog {
        id: "request-confirm",
        consequence: &consequence,
        detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}
