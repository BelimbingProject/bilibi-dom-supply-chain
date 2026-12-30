//! What a reader may do to a purchase request, on the list's rows and on the
//! request's own page: confirm or send a draft, or a submitted request that
//! is not yet in Workflow, cancel an open request, and draft an order from an
//! approved one. Every transition other than order creation waits for the
//! shared confirmation dialog.
use super::order_currency::{self, CurrencyFill};
use super::{capabilities_in, id, render, text, Core, Flash};
use crate::agent_operations::requests::{CANCEL, SUBMIT};
use crate::{OrderFromRequest, Request, RequestStatus, Supplier, MANAGE_ORDERS, MANAGE_REQUESTS};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Button, ButtonVariant, Choice, Combobox, ConfirmDialog, Field, Html, InputKind, RecordLink,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

const GONE: &str = "That purchase request is no longer available.";

/// A write that waits for confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Submit { requires_approval: bool },
    Cancel,
}

struct Pending {
    action: Action,
    request_id: i64,
    reason: String,
    expected: Option<String>,
}

#[derive(Template)]
#[template(path = "request_actions.html")]
struct Controls {
    id: i64,
    page: bool,
    submit: Html,
    order: Vec<Html>,
    links: Vec<Html>,
    cancel: Vec<Field>,
}

#[derive(Default)]
struct OrderDraft {
    supplier_id: String,
    currency_code: String,
    currency_fill: CurrencyFill,
}

#[derive(Default)]
pub(super) struct RequestActions {
    /// What the reader holds in each company that owns a shown request.
    grants: HashMap<i64, BTreeSet<&'static str>>,
    /// Active approval policy ID per company (`0` when no rule is published).
    /// Absent when a broken policy pointer failed closed.
    policies: HashMap<i64, i64>,
    orders: HashMap<i64, Vec<crate::orders::LinkedOrder>>,
    order_drafts: HashMap<i64, OrderDraft>,
    currency: Combobox,
    pending: Option<Pending>,
}

impl RequestActions {
    fn submittable(request: &Request) -> bool {
        request.status == RequestStatus::Draft
            || (request.status == RequestStatus::Submitted && request.approval_request_id.is_none())
    }

    /// Takes the reader's capabilities for every company shown and the active
    /// request-approval policy IDs for companies with a submittable request.
    pub(super) async fn grant(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        requests: &[Request],
        flash: &mut Flash,
    ) -> Result<()> {
        let mut companies = BTreeSet::new();
        let mut submittable = BTreeSet::new();
        for request in requests {
            companies.insert(request.company_id);
            if Self::submittable(request) {
                submittable.insert(request.company_id);
            }
        }
        self.grants.clear();
        self.policies.clear();
        for &company in &companies {
            let granted = capabilities_in(db, scope, company).await?;
            self.grants.insert(company, granted);
        }
        let visible: Vec<_> = companies
            .iter()
            .copied()
            .filter(|&company| self.holds(company, crate::VIEW))
            .collect();
        let ids: Vec<_> = requests.iter().map(|r| r.id).collect();
        self.orders =
            crate::orders::for_requests(&**db.get().await?, scope, &visible, &ids).await?;
        if requests
            .iter()
            .any(|r| r.status == RequestStatus::Approved && self.holds(r.company_id, MANAGE_ORDERS))
        {
            self.currency = crate::request_approval::currencies()?
                .combobox(
                    &**db.get().await?,
                    scope,
                    "order-from-currency",
                    "currency_code",
                    "",
                )
                .await?;
        }
        submittable.retain(|&company| self.holds(company, MANAGE_REQUESTS));
        if !submittable.is_empty() {
            let c = db.get_mut_to_read().await?;
            let tx = c.transaction().await?;
            let mut failed_policy = false;
            for company in submittable {
                match crate::request_approval::policy_on(&tx, scope, company).await {
                    Ok(policy_id) => {
                        self.policies.insert(company, policy_id);
                    }
                    Err(Error::Forbidden) => {}
                    Err(_) => {
                        failed_policy = true;
                    }
                }
            }
            tx.commit().await?;
            if failed_policy {
                flash.error(
                    "Check this company’s purchase request approval rule before continuing.",
                );
            }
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

    /// Fills the order currency for approved requests that have no currency of
    /// their own: supplier currency first, otherwise the buying company's.
    pub(super) async fn fill_currencies(
        &mut self,
        db: &Db,
        scope: &Scope,
        requests: &[Request],
        suppliers: &[Supplier],
    ) -> Result<()> {
        let grants = &self.grants;
        self.order_drafts.retain(|id, _| {
            requests.iter().any(|r| {
                r.id == *id
                    && r.status == RequestStatus::Approved
                    && grants
                        .get(&r.company_id)
                        .is_some_and(|granted| granted.contains(MANAGE_ORDERS))
            })
        });
        let mut suggested = HashMap::new();
        for request in requests {
            if request.status == RequestStatus::Approved
                && self.holds(request.company_id, MANAGE_ORDERS)
            {
                self.fill_currency_for(db, scope, request, suppliers, Some(&mut suggested))
                    .await?;
            }
        }
        Ok(())
    }

    pub(super) fn capture_order_form(
        &mut self,
        payload: &Value,
        requests: &[Request],
    ) -> Option<i64> {
        let request = find(requests, id(payload, "request_id"))?;
        if request.status != RequestStatus::Approved
            || !self.holds(request.company_id, MANAGE_ORDERS)
        {
            return None;
        }
        self.capture_order_draft(request.id, payload);
        Some(request.id)
    }

    pub(super) async fn order_form(
        &mut self,
        db: &Db,
        scope: &Scope,
        payload: &Value,
        requests: &[Request],
        suppliers: &[Supplier],
    ) -> Result<()> {
        let Some(request_id) = self.capture_order_form(payload, requests) else {
            return Ok(());
        };
        if let Some(request) = find(requests, Some(request_id)) {
            self.fill_currency_for(db, scope, request, suppliers, None)
                .await?;
        }
        Ok(())
    }

    fn capture_order_draft(&mut self, request_id: i64, payload: &Value) {
        let draft = self.order_drafts.entry(request_id).or_default();
        draft.supplier_id = text(payload, "supplier_id").to_owned();
        draft.currency_code = text(payload, "currency_code").to_owned();
    }

    async fn fill_currency_for(
        &mut self,
        db: &Db,
        scope: &Scope,
        request: &Request,
        suppliers: &[Supplier],
        suggested: Option<&mut HashMap<(i64, Option<i64>), CurrencyFill>>,
    ) -> Result<()> {
        if request
            .currency_code
            .as_deref()
            .is_some_and(|code| !code.trim().is_empty())
        {
            return Ok(());
        }
        let supplier_id = self
            .order_drafts
            .get(&request.id)
            .and_then(|draft| draft.supplier_id.parse::<i64>().ok())
            .filter(|id| {
                *id > 0
                    && suppliers
                        .iter()
                        .any(|s| s.id == *id && s.company_id == request.company_id)
            });
        let key = (request.company_id, supplier_id);
        let cached = suggested
            .as_deref()
            .and_then(|cache| cache.get(&key))
            .cloned();
        let next = match cached {
            Some(fill) => fill,
            None => {
                let fill =
                    order_currency::suggest(db, scope, suppliers, request.company_id, supplier_id)
                        .await?;
                if let Some(cache) = suggested {
                    cache.insert(key, fill.clone());
                }
                fill
            }
        };
        let draft = self.order_drafts.entry(request.id).or_default();
        if let Some(code) =
            order_currency::fill_order_currency(&draft.currency_code, &draft.currency_fill, &next)
        {
            draft.currency_code = code;
        }
        draft.currency_fill = next;
        Ok(())
    }

    fn permitted(&self, kind: &str, company: i64) -> bool {
        let capability = match kind {
            "submit" | "cancel" => MANAGE_REQUESTS,
            "create_order" => MANAGE_ORDERS,
            _ => match self.pending.as_ref().map(|pending| pending.action) {
                None => return true,
                Some(Action::Submit { .. } | Action::Cancel) => MANAGE_REQUESTS,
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
        let granted = capabilities_in(db, scope, request.company_id).await?;
        self.grants.clear();
        self.grants.insert(request.company_id, granted);
        if !self.permitted(kind, request.company_id) {
            flash.forbidden("work on purchase requests");
            return Ok(None);
        }
        match kind {
            "submit" => {
                if request.lines.is_empty() {
                    flash.error(crate::Refusal::NoLines.text());
                    return Ok(None);
                }
                let c = db.get_mut_to_read().await?;
                let tx = c.transaction().await?;
                let guard =
                    crate::request_guard::check((&tx).into(), scope, request.company_id, request)
                        .await;
                let review = if matches!(guard, Ok(Ok(()))) {
                    Some(
                        crate::request_approval::review_submit(
                            &tx,
                            scope,
                            request.company_id,
                            request,
                        )
                        .await,
                    )
                } else {
                    None
                };
                tx.commit().await?;
                match guard {
                    Ok(Ok(())) => {}
                    Ok(Err(refusal)) => {
                        flash.error(refusal.text());
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
                match review.expect("checked guard") {
                    Ok(Ok(quote)) => {
                        self.pending = Some(Pending {
                            action: Action::Submit {
                                requires_approval: quote.requires_approval,
                            },
                            request_id: request.id,
                            reason: String::new(),
                            expected: Some(quote.expected),
                        });
                    }
                    Ok(Err(refusal)) => {
                        flash.error(refusal.text());
                    }
                    Err(_) => {
                        flash.error(
                            "Check this company’s purchase request approval rule before continuing.",
                        );
                    }
                }
                Ok(None)
            }
            "cancel" => {
                self.pending = Some(Pending {
                    action: Action::Cancel,
                    request_id: request.id,
                    reason: text(payload, "reason").to_owned(),
                    expected: None,
                });
                Ok(None)
            }
            "create_order" => {
                self.capture_order_draft(request.id, payload);
                let redirect =
                    create_order(db, core, scope, credential, payload, request, flash).await?;
                if redirect.is_some() {
                    self.order_drafts.remove(&request.id);
                }
                Ok(redirect)
            }
            "confirm" => {
                if let Some(pending) = self.pending.take() {
                    run(db, core, scope, credential, pending, request, flash).await?;
                }
                Ok(None)
            }
            _ => Err(Error::Invalid),
        }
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
        let can_order = self.holds(request.company_id, MANAGE_ORDERS);
        let can_submit = can_manage && Self::submittable(request);
        let submit = if can_submit {
            if let Some(&policy_id) = self.policies.get(&request.company_id) {
                let requires_approval = policy_id != 0;
                let label = if requires_approval {
                    "Send for approval"
                } else if page {
                    "Confirm request"
                } else {
                    "Confirm"
                };
                let value = id.to_string();
                render(&Button {
                    id: &format!("request-submit-{id}"),
                    variant: if page {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    button_type: "button",
                    event: "submit",
                    name: "request_id",
                    value: &value,
                    body: Html::text(label),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            }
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
        let orders = self.orders.get(&id).map(Vec::as_slice).unwrap_or_default();
        let mut links = Vec::new();
        for linked in orders {
            links.push(render(&RecordLink {
                workspace: false,
                kind: crate::MODULE,
                record_id: &linked.id.to_string(),
                href: &super::orders::address(linked.id),
                class: "text-link hover:underline",
                body: Html::text(&format!(
                    "PO #{} ({})",
                    linked.number,
                    super::orders::label(linked.status.as_str())
                )),
            })?);
        }
        let order = if can_order && status == Approved {
            let draft = self.order_drafts.get(&id);
            let choices: Vec<_> = suppliers
                .iter()
                .filter(|s| s.company_id == request.company_id)
                .map(|s| Choice::new(&s.name, s.id.to_string()).detail(&s.code))
                .collect();
            let mut supplier = Combobox::new(format!("order-from-{id}-supplier"), "supplier_id")
                .aria_label("Supplier")
                .placeholder("Supplier")
                .wrapper_class("w-40")
                .value(draft.map_or("", |d| d.supplier_id.as_str()))
                .options(choices);
            supplier.attrs.required = true;
            let currency_value = draft
                .map(|d| d.currency_code.clone())
                .unwrap_or_else(|| request.currency_code.clone().unwrap_or_default());
            let mut currency = self
                .currency
                .clone()
                .id(format!("order-from-{id}-currency"))
                .aria_label("Currency")
                .placeholder("Currency")
                .wrapper_class("w-72 max-w-full")
                .value(currency_value);
            currency.attrs.required = true;
            vec![
                render(&hidden("order-from", "request_id", id.to_string()))?,
                render(&supplier)?,
                render(&currency)?,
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
        if links.is_empty() && submit.is_empty() && order.is_empty() && cancel.is_empty() {
            return Ok(Html::EMPTY);
        }
        render(&Controls {
            id,
            page,
            submit,
            links,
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
        Action::Submit {
            requires_approval: false,
        } => (SUBMIT, None, "Request confirmed."),
        Action::Submit {
            requires_approval: true,
        } => (SUBMIT, None, "Request sent for approval."),
        Action::Cancel => (CANCEL, Some(pending.reason.as_str()), "Request cancelled."),
    };
    let mut input = super::calls::action(request.company_id, "request_id", request.id, reason);
    if let Some(expected) = pending.expected {
        input["expected"] = json!(expected);
    }
    match super::calls::submit(db, core, scope, credential, "confirm", contract, input).await? {
        Ok(_) => flash.success(message),
        Err(refusal) => flash.error(refusal),
    }
    Ok(())
}

fn confirm_dialog(requests: &[Request], request_id: i64, action: Action) -> Result<Html> {
    let found = requests.iter().find(|request| request.id == request_id);
    let subject = found.map_or("this purchase request".to_owned(), |request| {
        format!("purchase request #{}", request.request_number)
    });
    let detail_title = found
        .map(|request| request.title.clone())
        .unwrap_or_default();
    let (consequence, detail, confirm, working) = match action {
        Action::Submit {
            requires_approval: false,
        } => (
            format!("Confirm {subject}?"),
            detail_title,
            "Confirm request",
            "Confirming…",
        ),
        Action::Submit {
            requires_approval: true,
        } => (
            format!("Send {subject} for approval?"),
            detail_title,
            "Send for approval",
            "Sending…",
        ),
        Action::Cancel => (
            format!("Cancel {subject}?"),
            "This cannot be undone.".into(),
            "Cancel request",
            "Cancelling…",
        ),
    };
    render(&ConfirmDialog {
        id: "request-confirm",
        consequence: &consequence,
        detail: &detail,
        confirm,
        working,
        confirm_event: "confirm",
        cancel_event: "dismiss",
    })
}
