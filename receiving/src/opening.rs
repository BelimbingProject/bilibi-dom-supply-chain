//! Opening receipts: goods that arrived before the company started here. One
//! call records and posts the receipt, so an opening draft never exists. The
//! order counts the goods as received, and Purchasing's order event tells
//! Finance on a normal order (an opening order publishes none). No Receiving
//! event is recorded, because Inventory would add stock that the opening
//! balance already holds.
use crate::lifecycle::{accepted, insert, purchasing, receivable, refuse, Draft, Header};
use crate::validate::{self, text};
use crate::*;
use rust_decimal::Decimal;

/// An opening order finished before the company started here and publishes no
/// payable event, so its lines take up to twice their ordered quantity.
const OPENING_ORDER_TOLERANCE: Decimal = Decimal::ONE_HUNDRED;

/// What a new opening receipt would write, or the one the reference holds.
pub(crate) enum Prepared {
    New {
        draft: Box<Draft>,
        tolerance: Decimal,
        order_opening: bool,
    },
    Recorded(Box<Receipt>),
}

pub(crate) async fn prepare(
    service: &Receiving,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    input: &NewOpeningReceipt,
) -> Result<std::result::Result<Prepared, Refusal>> {
    let reference = match text("reference", &input.reference, 100, true) {
        Ok(reference) => reference,
        Err(error) => return Ok(Err(Refusal::Invalid(vec![error]))),
    };
    let receipt = &input.receipt;
    // No default date: the goods arrived before today, so the caller says when.
    let header = match Header::checked(
        Some(receipt.received_on.as_deref().unwrap_or("")),
        &receipt.supplier_reference,
        &receipt.notes,
    ) {
        Ok(header) => header,
        Err(refusal) => return Ok(Err(refusal)),
    };
    // Look for the reference before any order rule: the first run may have
    // closed the order that a rerun names.
    if let Some(recorded) =
        records::by_opening_reference(client, scope.tenant(), company, &reference).await?
    {
        return Ok(if same(&recorded, receipt, &header) {
            Ok(Prepared::Recorded(Box::new(recorded)))
        } else {
            Err(Refusal::OpeningReferenceUsed(recorded.receipt_number))
        });
    }
    let future: bool = client
        .query_one(
            "SELECT $1::text::date > (now() AT TIME ZONE 'UTC')::date",
            &[&header.received_on],
        )
        .await?
        .try_get(0)?;
    if future {
        return Ok(Err(Refusal::Invalid(vec![FieldError::new(
            "received_on",
            "can't be in the future",
        )])));
    }
    let order = match receivable(service, client, scope, company, receipt.order_id).await? {
        Ok(order) => order,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let tolerance = if order.opening {
        OPENING_ORDER_TOLERANCE
    } else {
        records::settings(client, scope.tenant(), company)
            .await?
            .over_receipt_tolerance_percent
    };
    let lines = match validate::lines(&order, &receipt.lines, tolerance) {
        Ok(lines) => lines,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if lines.iter().any(|l| l.received_quantity > Decimal::ZERO) {
        authorize(
            client,
            scope,
            company,
            bilibi_supply_chain_purchasing::RECEIVE_ORDERS,
        )
        .await?;
    }
    Ok(Ok(Prepared::New {
        draft: Box::new(Draft {
            order_id: order.id,
            order_number: order.order_number,
            supplier_id: order.supplier_id,
            currency_code: Some(order.currency_code),
            reverses: None,
            reason: None,
            opening: true,
            opening_reference: reference,
            header,
            lines,
        }),
        tolerance,
        order_opening: order.opening,
    }))
}

/// Whether a rerun names the same facts. The recorded receipt may since have
/// been reversed; it still answers for its reference.
fn same(recorded: &Receipt, input: &NewReceipt, header: &Header) -> bool {
    let quantity = |field, value: &str| validate::number(field, value, true).ok();
    recorded.order_id == input.order_id
        && header.received_on.as_deref() == Some(recorded.received_on.as_str())
        && header.supplier_reference == recorded.supplier_reference
        && header.notes == recorded.notes
        && recorded.lines.len() == input.lines.len()
        && recorded.lines.iter().all(|line| {
            input
                .lines
                .iter()
                .find(|given| given.order_line_id == line.order_line_id)
                .is_some_and(|given| {
                    quantity("received_quantity", &given.received_quantity)
                        == Some(line.received_quantity)
                        && quantity("rejected_quantity", &given.rejected_quantity)
                            == Some(line.rejected_quantity)
                        && given.rejection_reason.trim()
                            == line.rejection_reason.as_deref().unwrap_or("")
                        && (given.unit_weight.trim().is_empty()
                            || validate::number("unit_weight", &given.unit_weight, false)
                                .ok()
                                .is_some_and(|weight| line.unit_weight == Some(weight)))
                })
        })
}

pub(crate) async fn record(
    service: &Receiving,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    input: &NewOpeningReceipt,
) -> Result<Outcome<OpeningReceipt>> {
    let (draft, tolerance) = match refuse!(prepare(service, tx.sql(), scope, company, input).await?)
    {
        Prepared::New {
            draft, tolerance, ..
        } => (*draft, tolerance),
        Prepared::Recorded(receipt) => {
            return Ok(Outcome::Saved(OpeningReceipt {
                receipt: *receipt,
                already_recorded: true,
            }))
        }
    };
    let receipt = insert(tx, scope, company, draft).await?;
    let accepted = accepted(&receipt).collect::<Vec<_>>();
    if !accepted.is_empty() {
        refuse!(purchasing(
            service
                .purchasing
                .record_receipt_in(tx, scope, company, receipt.order_id, &accepted, tolerance)
                .await?
        ));
    }
    let receipt =
        records::transition(tx, scope, company, receipt, ReceiptStatus::Posted, None).await?;
    Ok(Outcome::Saved(OpeningReceipt {
        receipt,
        already_recorded: false,
    }))
}
