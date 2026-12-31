//! Bilimbi Receiving writes. The facade owns commit/rollback; these functions
//! never open a transaction or reach Purchasing except through its facade.
use crate::records::{self, change, header_json, HEADER};
use crate::validate::{self, Checks};
use crate::*;
use bilibi_events::NewEvent;
use bilibi_supply_chain_purchasing::{
    DeliveryStatus, FieldError as PurchaseFieldError, Order, OrderStatus,
    Outcome as PurchaseOutcome, ReceiptSource, Refusal as PurchaseRefusal,
};
use rust_decimal::Decimal;
use serde_json::json;
use tokio_postgres::GenericClient;

macro_rules! refuse {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(reason) => return Ok(Outcome::Refused(reason)),
        }
    };
}
pub(crate) use refuse;

pub(crate) async fn configure(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    percent: &str,
) -> Result<Outcome<Settings>> {
    let percent = refuse!(validate::tolerance(percent).map_err(|e| Refusal::Invalid(vec![e])));
    let scope = scope.clone();
    tx.mutate(move |sql| Box::pin(async move {
        let row = sql.query_one("INSERT INTO supply_chain_receiving_settings(tenant_id,company_id,over_receipt_tolerance_percent,set_by_user_id,set_by_impersonator_id) VALUES($1,$2,$3,$4,$5) RETURNING id", &[&scope.tenant(), &company, &percent, &scope.user(), &scope.impersonator().map(|i| i.user())]).await?;
        let id = row.try_get(0)?;
        Ok(((), vec![change("setting", id, json!({}), json!({"id":id,"over_receipt_tolerance_percent":percent.to_string(),"set_by_user_id":scope.user(),"set_by_impersonator_id":scope.impersonator().map(|i| i.user())}))]))
    })).await?;
    // Bilimbi answers with the inserted row, so the value keeps the scale it
    // was entered with ("5", not the column's "5.0000") until the next read.
    let mut settings = records::settings(tx.sql(), tx.context().tenant, company).await?;
    settings.over_receipt_tolerance_percent = percent;
    Ok(Outcome::Saved(settings))
}

/// The order a normal receipt names. An opening order takes none: its goods
/// are in the opening balance, and a normal receipt would add stock.
async fn order(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<std::result::Result<ReceiptSource, Refusal>> {
    Ok(
        match receivable(service, client, scope, company, id).await? {
            Ok(order) if order.opening => Err(Refusal::OpeningOrder),
            found => found,
        },
    )
}

/// A sent or partially received order, opening or not.
pub(crate) async fn receivable(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<std::result::Result<ReceiptSource, Refusal>> {
    Ok(
        match service
            .purchasing
            .receipt_source_on(client, scope, company, id)
            .await?
        {
            None => Err(Refusal::OrderNotFound),
            Some(order)
                if matches!(
                    order.status,
                    OrderStatus::Sent | OrderStatus::PartiallyReceived
                ) =>
            {
                Ok(order)
            }
            Some(order) => Err(Refusal::OrderNotReceivable(order.status.as_str())),
        },
    )
}
fn draft(receipt: &Receipt, target: &'static str) -> std::result::Result<(), Refusal> {
    if receipt.status == ReceiptStatus::Draft {
        Ok(())
    } else {
        Err(Refusal::InvalidTransition {
            status: receipt.status.as_str(),
            target,
        })
    }
}

#[derive(Default)]
pub(crate) struct Header {
    pub(crate) received_on: Option<String>,
    pub(crate) supplier_reference: Option<String>,
    pub(crate) notes: Option<String>,
}
impl Header {
    pub(crate) fn checked(
        date: Option<&str>,
        reference: &str,
        notes: &str,
    ) -> std::result::Result<Self, Refusal> {
        let mut checks = Checks::default();
        let valid = Self {
            received_on: date.map(|d| checks.take(validate::date("received_on", d))),
            supplier_reference: checks.take(validate::text(
                "supplier_reference",
                reference,
                100,
                false,
            )),
            notes: checks.take(validate::text("notes", notes, 1000, false)),
        };
        checks.finish()?;
        Ok(valid)
    }
}
pub(crate) struct Draft {
    pub(crate) order_id: i64,
    pub(crate) order_number: i64,
    pub(crate) supplier_id: i64,
    /// The delivery notice answered: its id and number.
    pub(crate) notice: Option<(i64, i64)>,
    pub(crate) currency_code: Option<String>,
    pub(crate) reverses: Option<i64>,
    pub(crate) reason: Option<String>,
    pub(crate) opening: bool,
    pub(crate) opening_reference: Option<String>,
    pub(crate) header: Header,
    pub(crate) lines: Vec<ReceiptLine>,
}
pub(crate) async fn insert(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    draft: Draft,
) -> Result<Receipt> {
    let scope = scope.clone();
    let id = tx.mutate(move |sql| Box::pin(async move {
        let kind = if draft.reverses.is_some() { "reversal" } else { "receipt" };
        let h = &draft.header;
        let row = sql.query_one(&format!("INSERT INTO supply_chain_receiving_receipts AS r(tenant_id,company_id,kind,order_id,order_number,supplier_id,currency_code,reverses_receipt_id,reason,received_on,supplier_reference,notes,created_by_user_id,created_by_impersonator_id,opening,opening_reference,delivery_notice_id,delivery_notice_number,inserted_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,COALESCE($10::text::date,base_company_today($1,$2)),$11,$12,$13,$14,$15,$16,$17,$18,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING {HEADER}"), &[&scope.tenant(), &company, &kind, &draft.order_id, &draft.order_number, &draft.supplier_id, &draft.currency_code, &draft.reverses, &draft.reason, &h.received_on, &h.supplier_reference, &h.notes, &scope.user(), &scope.impersonator().map(|i| i.user()), &draft.opening, &draft.opening_reference, &draft.notice.map(|n| n.0), &draft.notice.map(|n| n.1)]).await?;
        let receipt = records::header(&row)?;
        let mut changes = vec![change("receipt", receipt.id, json!({}), header_json(&receipt))];
        records::insert_lines(sql, &scope, company, receipt.id, &draft.lines, &mut changes).await?;
        changes.push(records::insert_event(sql, &scope, company, &receipt, None, None).await?);
        Ok((receipt.id, changes))
    })).await?;
    records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)
}

/// The delivery notice a new receipt names: one of this order's that still
/// awaits goods. Purchasing owns the notice and checks the reader.
async fn notice(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    input: &NewReceipt,
) -> Result<std::result::Result<Option<(i64, i64)>, Refusal>> {
    let Some(id) = input.delivery_notice_id else {
        return Ok(Ok(None));
    };
    let found = match service
        .purchasing
        .notice_for_receipt_on(client, scope, company, id)
        .await
    {
        Ok(found) => found.filter(|notice| notice.order_id == input.order_id),
        Err(Error::NotFound | Error::Forbidden) => None,
        Err(error) => return Err(error),
    };
    Ok(match found {
        None => Err(Refusal::Purchasing(PurchaseRefusal::DeliveryNotFound)),
        Some(notice) if !notice.status.awaits_goods() => {
            Err(Refusal::Purchasing(PurchaseRefusal::InvalidTransition {
                status: notice.status.as_str(),
                target: "received",
            }))
        }
        Some(notice) => Ok(Some((notice.id, notice.notice_number))),
    })
}

pub(crate) async fn prepare_create(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    input: &NewReceipt,
) -> Result<std::result::Result<(), Refusal>> {
    let order = match order(service, client, scope, company, input.order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let tolerance = records::settings(client, scope.tenant(), company)
        .await?
        .over_receipt_tolerance_percent;
    if let Err(refusal) = validate::draft_lines(scope, &order, &input.lines, tolerance) {
        return Ok(Err(refusal));
    }
    if let Err(refusal) = Header::checked(
        input.received_on.as_deref(),
        &input.supplier_reference,
        &input.notes,
    ) {
        return Ok(Err(refusal));
    }
    if let Err(refusal) = notice(service, client, scope, company, input).await? {
        return Ok(Err(refusal));
    }
    Ok(Ok(()))
}

pub(crate) async fn create(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    input: &NewReceipt,
) -> Result<Outcome<Receipt>> {
    let order = refuse!(order(service, tx.sql(), scope, company, input.order_id).await?);
    let tolerance = records::settings(tx.sql(), scope.tenant(), company)
        .await?
        .over_receipt_tolerance_percent;
    let lines = refuse!(validate::draft_lines(
        scope,
        &order,
        &input.lines,
        tolerance
    ));
    let header = refuse!(Header::checked(
        input.received_on.as_deref(),
        &input.supplier_reference,
        &input.notes
    ));
    let notice = refuse!(notice(service, tx.sql(), scope, company, input).await?);
    Ok(Outcome::Saved(
        insert(
            tx,
            scope,
            company,
            Draft {
                order_id: order.id,
                order_number: order.order_number,
                supplier_id: order.supplier_id,
                notice,
                currency_code: Some(order.currency_code),
                reverses: None,
                reason: None,
                opening: false,
                opening_reference: None,
                header,
                lines,
            },
        )
        .await?,
    ))
}

pub(crate) async fn prepare_update(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    current: &Receipt,
    input: &ReceiptChanges,
) -> Result<std::result::Result<(Header, Option<Vec<ReceiptLine>>), Refusal>> {
    if let Err(reason) = draft(current, "draft") {
        return Ok(Err(reason));
    }
    let company = current.company_id;
    let header = match Header::checked(
        Some(input.received_on.as_deref().unwrap_or(&current.received_on)),
        input
            .supplier_reference
            .as_deref()
            .unwrap_or(current.supplier_reference.as_deref().unwrap_or("")),
        input
            .notes
            .as_deref()
            .unwrap_or(current.notes.as_deref().unwrap_or("")),
    ) {
        Ok(header) => header,
        Err(reason) => return Ok(Err(reason)),
    };
    let lines = if let Some(inputs) = &input.lines {
        if inputs.is_empty() {
            return Ok(Err(Refusal::NoLines));
        }
        let order = match order(service, client, scope, company, current.order_id).await? {
            Ok(order) => order,
            Err(reason) => return Ok(Err(reason)),
        };
        let tolerance = records::settings(client, scope.tenant(), company)
            .await?
            .over_receipt_tolerance_percent;
        match validate::lines(&order, inputs, tolerance) {
            Ok(lines) => Some(lines),
            Err(reason) => return Ok(Err(reason)),
        }
    } else {
        None
    };
    Ok(Ok((header, lines)))
}

pub(crate) async fn update(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &ReceiptChanges,
) -> Result<Outcome<Receipt>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::ReceiptNotFound));
    let (header, lines) = refuse!(prepare_update(service, tx.sql(), scope, &current, input).await?);
    let scope = scope.clone();
    tx.mutate(move |sql| Box::pin(async move {
        let h = header;
        let row = sql.query_one(&format!("UPDATE supply_chain_receiving_receipts AS r SET received_on=$4::text::date,supplier_reference=$5,notes=$6,updated_at=now() AT TIME ZONE 'UTC' WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"), &[&scope.tenant(), &company, &id, &h.received_on, &h.supplier_reference, &h.notes]).await?;
        let updated = records::header(&row)?;
        let mut changes = vec![change("receipt", id, header_json(&current), header_json(&updated))];
        if let Some(lines) = lines { records::replace_lines(sql, &scope, company, &current, &lines, &mut changes).await?; }
        Ok(((), changes))
    })).await?;
    Ok(Outcome::Saved(
        records::get(tx.sql(), tx.context().tenant, company, id, true)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn prepare_cancel(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
    reason: &str,
) -> Result<std::result::Result<(), Refusal>> {
    let Some(current) = records::get(client, scope.tenant(), company, id, false).await? else {
        return Ok(Err(Refusal::ReceiptNotFound));
    };
    if let Err(refusal) = draft(&current, "cancelled") {
        return Ok(Err(refusal));
    }
    if let Err(error) = validate::text("reason", reason, 500, true) {
        return Ok(Err(Refusal::Invalid(vec![error])));
    }
    Ok(Ok(()))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    reason: &str,
) -> Result<Outcome<Receipt>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::ReceiptNotFound));
    refuse!(draft(&current, "cancelled"));
    let reason =
        refuse!(validate::text("reason", reason, 500, true).map_err(|e| Refusal::Invalid(vec![e])));
    Ok(Outcome::Saved(
        records::transition(
            tx,
            scope,
            company,
            current,
            ReceiptStatus::Cancelled,
            reason,
        )
        .await?,
    ))
}

pub(crate) fn accepted(
    receipt: &Receipt,
) -> impl Iterator<Item = bilibi_supply_chain_purchasing::ReceiptLine> + '_ {
    receipt
        .lines
        .iter()
        .filter(|l| l.received_quantity > Decimal::ZERO)
        .map(|l| bilibi_supply_chain_purchasing::ReceiptLine {
            line_id: l.order_line_id,
            quantity: l.received_quantity,
        })
}
fn notice_outcome<T>(result: PurchaseOutcome<T>) -> std::result::Result<(), Refusal> {
    match result {
        PurchaseOutcome::Saved(_) => Ok(()),
        PurchaseOutcome::Refused(reason) => Err(Refusal::Purchasing(reason)),
        PurchaseOutcome::CompanyArchived => unreachable!("company lock held"),
    }
}
pub(crate) fn purchasing(result: PurchaseOutcome<Order>) -> std::result::Result<(), Refusal> {
    match result {
        PurchaseOutcome::Saved(_) => Ok(()),
        PurchaseOutcome::Refused(reason) => Err(Refusal::Purchasing(reason)),
        // The writable company is already locked by Receiving; its state
        // cannot become archived halfway through this transaction.
        PurchaseOutcome::CompanyArchived => unreachable!("company lock held"),
    }
}

fn check_post_quantities(
    current: &Receipt,
    order: &ReceiptSource,
    tolerance: Decimal,
) -> std::result::Result<(), Refusal> {
    let mut errors = Vec::new();
    for item in current
        .lines
        .iter()
        .filter(|l| l.received_quantity > Decimal::ZERO)
    {
        if let Some(line) = order
            .lines
            .iter()
            .find(|line| line.id == item.order_line_id)
        {
            let ceiling = line
                .quantity
                .saturating_mul(Decimal::ONE_HUNDRED + tolerance)
                / Decimal::ONE_HUNDRED;
            let message = match line.received_quantity.checked_add(item.received_quantity) {
                None => "is too large".into(),
                Some(value) if value.round_dp(4) != value => {
                    "can have at most 4 decimal places".into()
                }
                Some(value) if value <= ceiling => continue,
                Some(_) => validate::over_limit(line, item.received_quantity, ceiling, tolerance),
            };
            errors.push(PurchaseFieldError {
                field: "received_quantity",
                line: usize::try_from(item.line_number).ok(),
                message,
            });
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Refusal::Purchasing(PurchaseRefusal::Invalid(errors)))
    }
}

pub(crate) async fn prepare_post(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<std::result::Result<(), Refusal>> {
    let Some(current) = records::get(client, scope.tenant(), company, id, false).await? else {
        return Ok(Err(Refusal::ReceiptNotFound));
    };
    if let Err(refusal) = draft(&current, "posted") {
        return Ok(Err(refusal));
    }
    let order = match order(service, client, scope, company, current.order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let mut errors = Vec::new();
    for (i, l) in current.lines.iter().enumerate() {
        if !order.lines.iter().any(|s| s.id == l.order_line_id) {
            errors.push(FieldError {
                field: "order_line_id",
                line: Some(i + 1),
                message: "is not a current line of this order".into(),
            });
        }
    }
    if !errors.is_empty() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    if accepted(&current).next().is_some() {
        let tolerance = records::settings(client, scope.tenant(), company)
            .await?
            .over_receipt_tolerance_percent;
        if let Err(reason) = check_post_quantities(&current, &order, tolerance) {
            return Ok(Err(reason));
        }
        if let Some(id) = current.delivery_notice_id {
            let Some(notice) = service
                .purchasing
                .notice_for_receipt_on(client, scope, company, id)
                .await?
            else {
                return Ok(Err(Refusal::Purchasing(PurchaseRefusal::DeliveryNotFound)));
            };
            if !notice.status.awaits_goods() && notice.status != DeliveryStatus::Received {
                return Ok(Err(Refusal::Purchasing(
                    PurchaseRefusal::InvalidTransition {
                        status: notice.status.as_str(),
                        target: "received",
                    },
                )));
            }
        }
    }
    Ok(Ok(()))
}

pub(crate) async fn post(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Outcome<Receipt>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::ReceiptNotFound));
    refuse!(draft(&current, "posted"));
    let order = refuse!(order(service, tx.sql(), scope, company, current.order_id).await?);
    let mut refreshed = current.lines.clone();
    let mut errors = Vec::new();
    for (i, l) in refreshed.iter_mut().enumerate() {
        if let Some(source) = order.lines.iter().find(|s| s.id == l.order_line_id) {
            l.order_line_number = source.line_number;
            l.description = source.description.clone();
            l.unit = source.unit.clone();
            l.ordered_quantity = source.quantity;
            l.unit_price = source.unit_price;
            if l.unit_weight.is_none() {
                l.unit_weight = source.unit_weight;
            }
        } else {
            errors.push(FieldError {
                field: "order_line_id",
                line: Some(i + 1),
                message: "is not a current line of this order".into(),
            });
        }
    }
    if !errors.is_empty() {
        return Ok(Outcome::Refused(Refusal::Invalid(errors)));
    }
    let accepted = accepted(&current).collect::<Vec<_>>();
    if !accepted.is_empty() {
        let tolerance = records::settings(tx.sql(), scope.tenant(), company)
            .await?
            .over_receipt_tolerance_percent;
        let result = service
            .purchasing
            .record_receipt_in(tx, scope, company, current.order_id, &accepted, tolerance)
            .await?;
        // Purchasing sees only accepted rows. On a quantity refusal, use the
        // same receipt line numbers and limits as the posting preview.
        if matches!(
            &result,
            PurchaseOutcome::Refused(PurchaseRefusal::Invalid(_))
        ) {
            refuse!(check_post_quantities(&current, &order, tolerance));
        }
        refuse!(purchasing(result));
        if let Some(notice) = current.delivery_notice_id {
            refuse!(notice_outcome(
                service
                    .purchasing
                    .record_notice_receipt_in(tx, scope, company, notice, &accepted)
                    .await?
            ));
        }
    }
    let scope_copy = scope.clone();
    let copy = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            records::refresh_lines(sql, &scope_copy, company, &copy, &refreshed, &mut changes)
                .await?;
            Ok(((), changes))
        })
    })
    .await?;
    let posted =
        records::transition(tx, scope, company, current, ReceiptStatus::Posted, None).await?;
    publish(service, tx, company, &posted).await?;
    Ok(Outcome::Saved(posted))
}

pub(crate) async fn prepare_reverse(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
    input: &Reversal,
) -> Result<std::result::Result<(), Refusal>> {
    let Some(original) = records::get(client, scope.tenant(), company, id, false).await? else {
        return Ok(Err(Refusal::ReceiptNotFound));
    };
    if original.status != ReceiptStatus::Posted {
        return Ok(Err(Refusal::InvalidTransition {
            status: original.status.as_str(),
            target: "reversed",
        }));
    }
    if original.kind == ReceiptKind::Reversal {
        return Ok(Err(Refusal::ReversalNotReversible));
    }
    if original.reversed_by_receipt_id.is_some() {
        return Ok(Err(Refusal::ReceiptReversed));
    }
    if crate::landed_cost::has_active_for_receipt(client, scope.tenant(), company, original.id)
        .await?
    {
        return Ok(Err(Refusal::ReceiptHasLandedCosts));
    }
    if let Err(error) = validate::text("reason", &input.reason, 500, true) {
        return Ok(Err(Refusal::Invalid(vec![error])));
    }
    if let Err(refusal) = Header::checked(
        input.received_on.as_deref(),
        original.supplier_reference.as_deref().unwrap_or(""),
        &input.notes,
    ) {
        return Ok(Err(refusal));
    }
    let accepted: Vec<_> = accepted(&original).collect();
    if !accepted.is_empty() {
        let Some(order) = service
            .purchasing
            .order_receipt_state_on(client, scope, company, original.order_id)
            .await?
        else {
            return Ok(Err(Refusal::Purchasing(PurchaseRefusal::OrderNotFound)));
        };
        if !matches!(
            order.status,
            OrderStatus::PartiallyReceived | OrderStatus::Closed
        ) {
            return Ok(Err(Refusal::Purchasing(
                PurchaseRefusal::InvalidTransition {
                    status: order.status.as_str(),
                    target: "partially_received",
                },
            )));
        }
        let mut qty_errors = Vec::new();
        for (i, item) in accepted.iter().enumerate() {
            match order.lines.iter().find(|line| line.id == item.line_id) {
                None => qty_errors.push(PurchaseFieldError {
                    field: "line_id",
                    line: Some(i + 1),
                    message: "is not a current line of this order".into(),
                }),
                Some(line) if line.received_quantity < item.quantity => {
                    qty_errors.push(PurchaseFieldError {
                        field: "received_quantity",
                        line: Some(i + 1),
                        message: "exceeds what was received".into(),
                    });
                }
                _ => {}
            }
        }
        if !qty_errors.is_empty() {
            return Ok(Err(Refusal::Purchasing(PurchaseRefusal::Invalid(
                qty_errors,
            ))));
        }
    }
    Ok(Ok(()))
}

pub(crate) async fn reverse(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &Reversal,
) -> Result<Outcome<Receipt>> {
    let original = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::ReceiptNotFound));
    if original.status != ReceiptStatus::Posted {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: original.status.as_str(),
            target: "reversed",
        }));
    }
    if original.kind == ReceiptKind::Reversal {
        return Ok(Outcome::Refused(Refusal::ReversalNotReversible));
    }
    if original.reversed_by_receipt_id.is_some() {
        return Ok(Outcome::Refused(Refusal::ReceiptReversed));
    }
    if crate::landed_cost::has_active_for_receipt(tx.sql(), scope.tenant(), company, original.id)
        .await?
    {
        return Ok(Outcome::Refused(Refusal::ReceiptHasLandedCosts));
    }
    let reason =
        refuse!(validate::text("reason", &input.reason, 500, true)
            .map_err(|e| Refusal::Invalid(vec![e])));
    let header = refuse!(Header::checked(
        input.received_on.as_deref(),
        original.supplier_reference.as_deref().unwrap_or(""),
        &input.notes
    ));
    let reversal = insert(
        tx,
        scope,
        company,
        Draft {
            order_id: original.order_id,
            order_number: original.order_number,
            supplier_id: original.supplier_id,
            notice: original
                .delivery_notice_id
                .zip(original.delivery_notice_number),
            currency_code: original.currency_code.clone(),
            reverses: Some(id),
            reason: reason.clone(),
            opening: original.opening,
            opening_reference: None,
            header,
            lines: original.lines.clone(),
        },
    )
    .await?;
    let accepted = accepted(&original).collect::<Vec<_>>();
    if !accepted.is_empty() {
        refuse!(purchasing(
            service
                .purchasing
                .reverse_receipt_in(
                    tx,
                    scope,
                    company,
                    original.order_id,
                    &accepted,
                    reason.as_deref().unwrap_or("")
                )
                .await?
        ));
        if let Some(notice) = original.delivery_notice_id {
            refuse!(notice_outcome(
                service
                    .purchasing
                    .reverse_notice_receipt_in(tx, scope, company, notice, &accepted)
                    .await?
            ));
        }
    }
    let posted =
        records::transition(tx, scope, company, reversal, ReceiptStatus::Posted, reason).await?;
    publish(service, tx, company, &posted).await?;
    Ok(Outcome::Saved(posted))
}

/// One independently consumable line fact per event avoids imposing the
/// Platform's 100-member/64-KiB event bounds on a valid multi-line receipt.
/// An opening receipt and its reversal publish nothing: their stock belongs to
/// the opening balance, and Inventory moves stock on these events.
async fn publish(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    company: i64,
    receipt: &Receipt,
) -> Result<()> {
    if receipt.opening {
        return Ok(());
    }
    let posting = receipt
        .events
        .iter()
        .find(|e| e.to_status == ReceiptStatus::Posted)
        .ok_or(Error::Internal)?;
    let row = tx.sql().query_one("SELECT to_char(occurred_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM supply_chain_receiving_receipt_events WHERE tenant_id=$1 AND company_id=$2 AND id=$3", &[&tx.context().tenant, &company, &posting.id]).await?;
    let posted_at: String = row.try_get(0)?;
    let name = if receipt.kind == ReceiptKind::Receipt {
        GOODS_RECEIVED
    } else {
        RECEIPT_REVERSED
    };
    let subject = format!("order:{}", receipt.order_id);
    for line in &receipt.lines {
        let key = format!("posting:{}:line:{}", posting.id, line.line_number);
        service.events.record(tx, NewEvent {
            name, subject: &subject, key: &key,
            payload: json!({
                "company_id":company,"posting_id":posting.id,"posted_at":posted_at,
                "receipt_id":receipt.id,"receipt_number":receipt.receipt_number,"kind":receipt.kind.as_str(),
                "order_id":receipt.order_id,"order_number":receipt.order_number,"supplier_id":receipt.supplier_id,
                "reverses_receipt_id":receipt.reverses_receipt_id,"reason":receipt.reason,
                "received_on":receipt.received_on,"supplier_reference":receipt.supplier_reference,"notes":receipt.notes,
                "part_index":line.line_number,"part_count":receipt.lines.len(),"line":records::line_json(line),
            }),
        }).await?;
    }
    Ok(())
}
