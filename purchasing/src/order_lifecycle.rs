//! A purchase order's lifecycle (Bilimbi `create_order/3`,
//! `create_order_from_request/4`, `update_order/4` and the transitions):
//! draft, submitted, approved, sent, closed or cancelled, with a submitted
//! order returned to draft for correction. Every creation and transition
//! writes its history row in the same mutation. Private to the facade.
mod draft;
pub(crate) use draft::{prepare_update, update};

use crate::approvals::{self, Document};
use crate::orders::{
    active_supplier, actor, currency_code, insert_charges, insert_event, insert_header,
    insert_lines, locked, mark_charge_currencies, require_status, saved, transition,
    validate_charges, validate_lines, Amendable, LineSource, Stamps, ValidCharge, ValidLine,
};
use crate::validate::{optional_text, reason, Checks, BLANK};
use crate::{
    requests, FieldError, NewOrder, NewOrderLine, Order, OrderStatus, Outcome, Refusal,
    RequestStatus, APPROVE_ORDERS,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalOutcome;
use serde_json::{json, Map, Value};
use tokio_postgres::GenericClient;

/// Answers the refusal of a `Result<_, Refusal>` step as the outcome.
macro_rules! refuse {
    ($step:expr) => {
        match $step {
            Ok(value) => value,
            Err(refusal) => return Ok(Outcome::Refused(refusal)),
        }
    };
}
pub(crate) use refuse;

pub(crate) struct PreparedOrder {
    pub(crate) supplier_id: i64,
    pub(crate) currency_code: String,
    pub(crate) header: Amendable,
    pub(crate) lines: Vec<ValidLine>,
    pub(crate) charges: Vec<ValidCharge>,
    pub(crate) stored: Value,
}

async fn check_custom_fields(
    client: &(impl GenericClient + Sync),
    lock: Option<&tokio_postgres::Transaction<'_>>,
    scope: &Scope,
    checks: &mut Checks,
    submitted: &Map<String, Value>,
    current: &Map<String, Value>,
) -> Result<Value> {
    match crate::custom::check_store(
        client,
        lock,
        scope,
        crate::custom::ORDER,
        submitted,
        current,
    )
    .await?
    {
        Ok(stored) => Ok(stored),
        Err(errors) => {
            for error in errors {
                checks.take(Err::<(), _>(error));
            }
            Ok(Value::Object(current.clone()))
        }
    }
}

pub(crate) async fn prepare_insert(
    client: &(impl GenericClient + Sync),
    lock: Option<&tokio_postgres::Transaction<'_>>,
    scope: &Scope,
    company_id: i64,
    input: &NewOrder,
    source: LineSource<'_>,
) -> Result<std::result::Result<PreparedOrder, Refusal>> {
    let tenant = scope.tenant();
    if let Some(supplier_id) = input.supplier_id {
        if let Err(refusal) = active_supplier(client, tenant, company_id, supplier_id).await? {
            return Ok(Err(refusal));
        }
    }
    let mut checks = Checks::default();
    let supplier_id = checks.take(
        input
            .supplier_id
            .ok_or_else(|| FieldError::new("supplier_id", BLANK)),
    );
    let currency_code = checks.take(currency_code(&input.currency_code));
    let mut amendable = Amendable::default();
    amendable.apply(
        &mut checks,
        Some(&input.reference),
        Some(&input.notes),
        Some(&input.expected_on),
        Some(&input.deliver_to),
    );
    let ask = (supplier_id > 0 && currency_code.len() == 3).then_some(crate::prices::PriceAsk {
        supplier_id,
        currency_code: &currency_code,
        on: amendable.expected_on.as_deref(),
    });
    let valid_lines = validate_lines(
        client,
        tenant,
        company_id,
        &mut checks,
        &input.lines,
        source,
        ask,
    )
    .await?;
    let valid_charges = validate_charges(
        client,
        scope,
        company_id,
        &mut checks,
        &input.charges,
        &currency_code,
    )
    .await?;
    let stored = check_custom_fields(
        client,
        lock,
        scope,
        &mut checks,
        &input.custom_fields,
        &Map::new(),
    )
    .await?;
    if let Err(errors) = checks.finish() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    Ok(Ok(PreparedOrder {
        supplier_id,
        currency_code,
        header: amendable,
        lines: valid_lines,
        charges: valid_charges,
        stored,
    }))
}

/// Bilimbi `insert_order/4`: the supplier first (a refusal of its own), then
/// every field and line, then the header, lines and creation history row in
/// one mutation.
pub(crate) async fn insert(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &NewOrder,
    request_id: Option<i64>,
    opening_reference: Option<&str>,
    source: LineSource<'_>,
) -> Result<Outcome<Order>> {
    let tenant = scope.tenant();
    let PreparedOrder {
        supplier_id,
        currency_code,
        header: amendable,
        lines: valid_lines,
        charges: valid_charges,
        stored,
    } = refuse!(prepare_insert(tx.sql(), Some(tx.sql()), scope, company_id, input, source).await?);
    refuse!(mark_charge_currencies(tx, scope, &valid_charges).await?);
    let actor = actor(scope);
    let opening_reference = opening_reference.map(str::to_owned);
    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let mut order = insert_header(
                    sql,
                    tenant,
                    company_id,
                    request_id,
                    supplier_id,
                    &currency_code,
                    &amendable,
                    actor,
                    &stored,
                    opening_reference.as_deref(),
                )
                .await?;
                let mut changes = Vec::new();
                order.lines = insert_lines(
                    sql,
                    tenant,
                    company_id,
                    order.id,
                    None,
                    &valid_lines,
                    &mut changes,
                )
                .await?;
                order.charges = insert_charges(
                    sql,
                    tenant,
                    company_id,
                    order.id,
                    &valid_charges,
                    &mut changes,
                )
                .await?;
                changes
                    .push(insert_event(sql, tenant, company_id, &order, None, actor, None).await?);
                changes.insert(
                    0,
                    Change {
                        kind: "supply_chain.purchasing.order".into(),
                        id: order.id,
                        old: json!({}),
                        new: crate::orders::to_json(&order),
                    },
                );
                Ok((order.id, changes))
            })
        })
        .await?;
    saved(tx, scope, company_id, id).await
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &NewOrder,
) -> Result<Outcome<Order>> {
    insert(
        tx,
        scope,
        company_id,
        input,
        None,
        None,
        LineSource::Entered,
    )
    .await
}

fn build_from_request(
    request: &crate::Request,
    input: &crate::OrderFromRequest,
) -> std::result::Result<NewOrder, Refusal> {
    if request.status != RequestStatus::Approved {
        return Err(Refusal::InvalidTransition {
            status: request.status.as_str(),
            target: "ordered",
        });
    }
    let same_currency = request
        .currency_code
        .as_deref()
        .is_none_or(|code| code.eq_ignore_ascii_case(input.currency_code.trim()));
    let lines = match &input.lines {
        Some(lines) => lines.clone(),
        None => request
            .lines
            .iter()
            .map(|line| NewOrderLine {
                description: line.description.clone(),
                external_item_ref: line.external_item_ref.clone().unwrap_or_default(),
                quantity: line.quantity.to_string(),
                unit: line.unit.clone(),
                unit_price: line
                    .estimated_unit_price
                    .filter(|_| same_currency)
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "0".into()),
                requested_on: request.needed_on.clone(),
                ..NewOrderLine::default()
            })
            .collect(),
    };
    Ok(NewOrder {
        supplier_id: input.supplier_id,
        currency_code: input.currency_code.clone(),
        deliver_to: input.deliver_to.clone(),
        reference: input.reference.clone(),
        notes: input.notes.clone(),
        expected_on: if input.expected_on.trim().is_empty() {
            request.needed_on.clone().unwrap_or_default()
        } else {
            input.expected_on.clone()
        },
        lines,
        charges: Vec::new(),
        custom_fields: Map::new(),
    })
}

fn request_prices(input: &crate::OrderFromRequest) -> LineSource<'static> {
    if input.lines.is_some() {
        LineSource::Entered
    } else {
        LineSource::Estimates
    }
}

pub(crate) async fn prepare_from_request(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    input: &crate::OrderFromRequest,
) -> Result<std::result::Result<PreparedOrder, Refusal>> {
    let Some(request) = requests::get(client, scope, company_id, request_id).await? else {
        return Ok(Err(Refusal::RequestNotFound));
    };
    let order = match build_from_request(&request, input) {
        Ok(order) => order,
        Err(refusal) => return Ok(Err(refusal)),
    };
    prepare_insert(
        client,
        None,
        scope,
        company_id,
        &order,
        request_prices(input),
    )
    .await
}

/// An approved request ordered, perhaps more than once (from two suppliers,
/// say); without `lines` its prices come from agreements then estimates.
pub(crate) async fn create_from_request(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    input: &crate::OrderFromRequest,
) -> Result<Outcome<Order>> {
    let request = refuse!(requests::locked(tx, scope, company_id, request_id).await?);
    let order = refuse!(build_from_request(&request, input));
    // A request's custom fields belong to that record type. The new order starts empty.
    let request = Some(request.id);
    insert(
        tx,
        scope,
        company_id,
        &order,
        request,
        None,
        request_prices(input),
    )
    .await
}

pub(crate) async fn check_submit(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    order: &Order,
) -> Result<std::result::Result<(), Refusal>> {
    if order.approval_pending {
        return Ok(Err(Refusal::ManagedByWorkflow));
    }
    let resubmittable = order.status == OrderStatus::Submitted
        && (order.approval_request_id.is_none() || order.amendment_count > 0);
    if order.status != OrderStatus::Draft && !resubmittable {
        return Ok(Err(Refusal::InvalidTransition {
            status: order.status.as_str(),
            target: "submitted",
        }));
    }
    if order.lines.is_empty() {
        return Ok(Err(Refusal::NoLines));
    }
    if active_supplier(client, tenant, company_id, order.supplier_id)
        .await?
        .is_err()
    {
        return Ok(Err(Refusal::SupplierInactive));
    }
    Ok(Ok(()))
}

/// Confirms a draft order directly when the company has no published approval
/// rule, or submits it into Workflow when a rule is published.
pub(crate) async fn submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    expected: Option<&str>,
) -> Result<Outcome<Order>> {
    let order = refuse!(locked(tx, scope, company_id, order_id).await?);
    refuse!(check_submit(tx.sql(), scope.tenant(), company_id, &order).await?);
    use crate::order_approval::Submission;
    let route = crate::order_approval::submission(tx.sql(), scope, &order).await?;
    if expected.is_some_and(|given| given != crate::order_approval::submit_expected(&order, route))
    {
        return Ok(Outcome::Refused(Refusal::RuleChanged));
    }
    if route == Submission::Ask {
        // Only the reviewed handoff may notify people. A raw attempt to
        // confirm without the direct grant is still refused.
        if expected.is_none() {
            return Err(Error::Forbidden);
        }
        if order.confirmation_requested {
            return Ok(Outcome::Refused(Refusal::SubmitRefused(
                "This draft is already waiting for confirmation.".into(),
            )));
        }
        if !approvals::ask_for_confirmation(tx, scope, &order).await? {
            return Ok(Outcome::Refused(Refusal::SubmitRefused(
                "Ask an administrator to set up a purchase order approval rule.".into(),
            )));
        }
        let tenant = scope.tenant();
        tx.mutate(move |sql| Box::pin(async move {
            sql.query_one("UPDATE supply_chain_purchasing_orders SET confirmation_requested=true, updated_at=now() AT TIME ZONE 'UTC'
                WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status='draft' AND NOT confirmation_requested RETURNING id",
                &[&tenant,&company_id,&order_id]).await?;
            Ok(((), vec![Change { kind: "supply_chain.purchasing.order".into(), id:order_id,
                old: json!({"confirmation_requested":false}), new: json!({"confirmation_requested":true}) }]))
        })).await?;
        return saved(tx, scope, company_id, order_id).await;
    }
    if order.status == OrderStatus::Submitted && order.approval_request_id.is_none() {
        if route == Submission::Direct {
            return Ok(Outcome::Refused(Refusal::ApprovalRuleRequired));
        }
        let request_id =
            crate::order_approval::submit_round(tx, scope, order.id, order.version, None).await?;
        crate::order_approval::link_workflow(tx, company_id, &order, request_id).await?;
        return saved(tx, scope, company_id, order_id).await;
    }
    if route == Submission::Direct {
        return transition(
            tx,
            scope,
            company_id,
            order,
            OrderStatus::Approved,
            Stamps::DirectConfirmed,
            None,
        )
        .await;
    }
    let Outcome::Saved(submitted) = transition(
        tx,
        scope,
        company_id,
        order,
        OrderStatus::Submitted,
        Stamps::Submitted,
        None,
    )
    .await?
    else {
        return Err(Error::Internal);
    };
    let request_id = crate::order_approval::submit_round(
        tx,
        scope,
        submitted.id,
        submitted.version,
        submitted.approval_request_id,
    )
    .await?;
    crate::order_approval::link_workflow(tx, company_id, &submitted, request_id).await?;
    saved(tx, scope, company_id, order_id).await
}

/// Applies the terminal outcome of a `base/workflow` approval round inside
/// Workflow's own mutation transaction.
pub(crate) async fn apply_workflow_outcome(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    outcome: ApprovalOutcome,
    reason_text: &str,
) -> Result<Outcome<Order>> {
    let order = locked(tx, scope, company_id, order_id)
        .await?
        .map_err(|_| Error::NotFound)?;
    if order.status != OrderStatus::Submitted || !order.approval_pending {
        return Err(Error::Conflict);
    }
    let note = match outcome {
        ApprovalOutcome::Approved => optional_text("reason", reason_text, 500).unwrap_or(None),
        ApprovalOutcome::Rejected => optional_text("reason", reason_text, 500)
            .unwrap_or(None)
            .or_else(|| Some("Rejected in approval.".into())),
        ApprovalOutcome::Recalled => optional_text("reason", reason_text, 500)
            .unwrap_or(None)
            .or_else(|| Some("Recalled from approval.".into())),
    };
    if outcome == ApprovalOutcome::Approved {
        return transition(
            tx,
            scope,
            company_id,
            order,
            OrderStatus::Approved,
            Stamps::Approved,
            note,
        )
        .await;
    }
    let happened = if order.amendment_count == 0 {
        "was returned to draft"
    } else if outcome == ApprovalOutcome::Rejected {
        "amendment was rejected"
    } else {
        "amendment was recalled"
    };
    let document = Document::order(&order);
    approvals::refused(
        tx,
        scope,
        &document,
        happened,
        note.as_deref().unwrap_or_default(),
    )
    .await?;
    let (to, stamps) = if order.amendment_count == 0 {
        (OrderStatus::Draft, Stamps::Returned)
    } else {
        (OrderStatus::Submitted, Stamps::AmendmentReturned)
    };
    transition(tx, scope, company_id, order, to, stamps, note).await
}

pub(crate) fn check_send(order: &Order) -> std::result::Result<(), Refusal> {
    require_status(order, &[OrderStatus::Approved], "sent")
}

pub(crate) async fn send(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    emailed: bool,
) -> Result<Outcome<Order>> {
    let order = refuse!(locked(tx, scope, company_id, order_id).await?);
    if emailed {
        refuse!(check_send(&order));
    } else {
        refuse!(crate::order_email::check_manual_send(tx.sql(), scope.tenant(), &order).await?);
    }
    let to = OrderStatus::Sent;
    transition(
        tx,
        scope,
        company_id,
        order,
        to,
        Stamps::Sent,
        emailed.then(|| "Emailed to supplier".into()),
    )
    .await
}

pub(crate) fn check_close(
    order: &Order,
    reason_text: &str,
) -> std::result::Result<Option<String>, Refusal> {
    let receivable = [OrderStatus::Sent, OrderStatus::PartiallyReceived];
    require_status(order, &receivable, "closed")?;
    reason(reason_text, true).map_err(|e| Refusal::Invalid(vec![e]))
}

/// A sent or partially received order closed short, with a reason.
pub(crate) async fn close(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    reason_text: &str,
) -> Result<Outcome<Order>> {
    let order = refuse!(locked(tx, scope, company_id, order_id).await?);
    let reason = refuse!(check_close(&order, reason_text));
    let to = OrderStatus::Closed;
    transition(tx, scope, company_id, order, to, Stamps::Closed, reason).await
}

pub(crate) async fn check_cancel(
    client: &dyn bilibi_agent_api::OperationClient,
    scope: &Scope,
    company_id: i64,
    order: &Order,
    reason_text: &str,
) -> Result<std::result::Result<Option<String>, Refusal>> {
    if let Err(refusal) = check_cancellation(client, scope, company_id, order).await? {
        return Ok(Err(refusal));
    }
    if let Err(refusal) =
        crate::order_email::check_not_leaving(client, scope.tenant(), order).await?
    {
        return Ok(Err(refusal));
    }
    Ok(reason(reason_text, true).map_err(|e| Refusal::Invalid(vec![e])))
}

/// Any open order cancelled with a reason, never with goods received
/// against it. Cancelling an order an approver approved undoes that
/// decision. The reviewer can do that without becoming a buyer.
pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    reason_text: &str,
) -> Result<Outcome<Order>> {
    let order = refuse!(locked(tx, scope, company_id, order_id).await?);
    let reason = refuse!(check_cancel(tx.sql(), scope, company_id, &order, reason_text).await?);
    let to = OrderStatus::Cancelled;
    // An amended order cannot go back to draft, so cancelling is how an
    // approver refuses it.
    if order.status == OrderStatus::Submitted {
        let document = Document::order(&order);
        let why = reason.as_deref().unwrap_or_default();
        approvals::refused(tx, scope, &document, "was cancelled", why).await?;
    }
    transition(tx, scope, company_id, order, to, Stamps::Cancelled, reason).await
}

pub(crate) async fn check_cancellation(
    client: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    company_id: i64,
    order: &Order,
) -> Result<std::result::Result<(), Refusal>> {
    if order.approval_pending {
        return Ok(Err(Refusal::ManagedByWorkflow));
    }
    let open = [
        OrderStatus::Draft,
        OrderStatus::Submitted,
        OrderStatus::Approved,
        OrderStatus::Sent,
        OrderStatus::PartiallyReceived,
    ];
    if let Err(reason) = require_status(order, &open, "cancelled") {
        return Ok(Err(reason));
    }
    if order
        .lines
        .iter()
        .any(|line| line.received_quantity > rust_decimal::Decimal::ZERO)
    {
        return Ok(Err(Refusal::GoodsReceived));
    }
    let key = if had_approver_decision_recorded(client, order).await? {
        APPROVE_ORDERS
    } else {
        crate::MANAGE_ORDERS
    };
    crate::authorize(client, scope, company_id, key).await?;
    Ok(Ok(()))
}

pub(crate) fn had_approver_decision(order: &Order) -> bool {
    order.approved_by_user_id.is_some()
        || order.events.iter().any(|event| {
            event.from_status == Some(OrderStatus::Submitted)
                && event.to_status == OrderStatus::Approved
        })
}

async fn had_approver_decision_recorded(
    client: &dyn bilibi_tenancy::ProofClient,
    order: &Order,
) -> Result<bool> {
    let recorded = had_approver_decision(order);
    if recorded || !order.events.is_empty() {
        return Ok(recorded);
    }
    let from = OrderStatus::Submitted.as_str();
    let to = OrderStatus::Approved.as_str();
    Ok(client
        .query_opt(
            "SELECT 1 FROM supply_chain_purchasing_order_events \
             WHERE order_id=$1 AND from_status=$2 AND to_status=$3",
            &[&order.id, &from, &to],
        )
        .await?
        .is_some())
}
