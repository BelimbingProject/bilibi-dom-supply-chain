//! Opening orders: purchase orders that finished before the company started
//! here. One call takes the order to sent, so past receipts can be recorded
//! against it. It was approved in the previous system, so no second person
//! approves it, and the history names who recorded it. It publishes no order
//! event (`order_events`): Finance would take it for an order still to bill.
use crate::order_lifecycle::{insert, prepare_insert, refuse, PreparedOrder};
use crate::orders::{self, transition, Stamps};
use crate::validate::{decimal, required_text, BLANK};
use crate::{
    FieldError, NewOpeningOrder, NewOrder, OpeningOrder, Order, OrderStatus, Outcome, Refusal,
};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::Map;
use tokio_postgres::GenericClient;

const REASON: &str = "Opening order: approved before the company started here.";

/// What a new opening order would write, or the one the reference holds.
pub(crate) enum Prepared {
    New {
        reference: String,
        order: Box<NewOrder>,
        valid: Box<PreparedOrder>,
    },
    Recorded(Box<Order>),
}

pub(crate) async fn prepare(
    client: &(impl GenericClient + Sync),
    lock: Option<&tokio_postgres::Transaction<'_>>,
    scope: &Scope,
    company_id: i64,
    input: &NewOpeningOrder,
) -> Result<std::result::Result<Prepared, Refusal>> {
    let reference = match required_text("opening_reference", &input.opening_reference, 100) {
        Ok(reference) => reference,
        Err(error) => return Ok(Err(Refusal::Invalid(vec![error]))),
    };
    // Look for the reference before any other rule: the supplier may have
    // been deactivated since the first run.
    if let Some(recorded) =
        orders::by_opening_reference(client, scope, company_id, &reference).await?
    {
        return Ok(if same(&recorded, input) {
            Ok(Prepared::Recorded(Box::new(recorded)))
        } else {
            Err(Refusal::OpeningReferenceUsed(recorded.order_number))
        });
    }
    if input.lines.is_empty() {
        return Ok(Err(Refusal::NoLines));
    }
    // A blank price is never filled from an agreement of today.
    let unpriced: Vec<FieldError> = input
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.unit_price.trim().is_empty())
        .map(|(index, _)| FieldError {
            line: Some(index + 1),
            ..FieldError::new("unit_price", BLANK)
        })
        .collect();
    if !unpriced.is_empty() {
        return Ok(Err(Refusal::Invalid(unpriced)));
    }
    let order = NewOrder {
        supplier_id: input.supplier_id,
        currency_code: input.currency_code.clone(),
        reference: input.reference.clone(),
        notes: input.notes.clone(),
        expected_on: input.expected_on.clone(),
        lines: input.lines.clone(),
        ..NewOrder::default()
    };
    let valid = prepare_insert(client, lock, scope, company_id, &order, &Map::new()).await?;
    Ok(valid.map(|valid| Prepared::New {
        reference,
        order: Box::new(order),
        valid: Box::new(valid),
    }))
}

/// Whether a rerun names the same facts, whatever happened to the order since.
fn same(recorded: &Order, input: &NewOpeningOrder) -> bool {
    let text =
        |stored: &Option<String>, given: &str| stored.as_deref().unwrap_or("") == given.trim();
    let number = |field, given: &str| decimal(field, given, 4).ok();
    input.supplier_id == Some(recorded.supplier_id)
        && recorded
            .currency_code
            .eq_ignore_ascii_case(input.currency_code.trim())
        && text(&recorded.reference, &input.reference)
        && text(&recorded.notes, &input.notes)
        && text(&recorded.expected_on, &input.expected_on)
        && recorded.lines.len() == input.lines.len()
        && recorded
            .lines
            .iter()
            .zip(&input.lines)
            .all(|(line, given)| {
                line.description == given.description.trim()
                    && text(&line.external_item_ref, &given.external_item_ref)
                    && line.unit == given.unit.trim()
                    && number("quantity", &given.quantity) == Some(Some(line.quantity))
                    && number("unit_price", &given.unit_price) == Some(Some(line.unit_price))
                    && number("unit_weight", &given.unit_weight) == Some(line.unit_weight)
                    && line.tax_code_id == given.tax_code_id
            })
}

pub(crate) async fn record(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &NewOpeningOrder,
) -> Result<Outcome<OpeningOrder>> {
    let prepared = prepare(tx.sql(), Some(tx.sql()), scope, company_id, input).await?;
    let (reference, order) = match refuse!(prepared) {
        Prepared::New {
            reference, order, ..
        } => (reference, order),
        Prepared::Recorded(order) => {
            return Ok(Outcome::Saved(OpeningOrder {
                order: *order,
                already_recorded: true,
            }))
        }
    };
    let fields = Map::new();
    let mut outcome = insert(
        tx,
        scope,
        company_id,
        &order,
        None,
        Some(&reference),
        &fields,
    )
    .await?;
    for (to, stamps) in [
        (OrderStatus::Submitted, Stamps::Submitted),
        (OrderStatus::Approved, Stamps::Approved),
        (OrderStatus::Sent, Stamps::Sent),
    ] {
        // Refused after the same checks passed: nothing half-made may commit.
        let Outcome::Saved(order) = outcome else {
            return Err(Error::Internal);
        };
        let reason = Some(REASON.to_owned());
        outcome = transition(tx, scope, company_id, order, to, stamps, reason).await?;
    }
    match outcome {
        Outcome::Saved(order) => Ok(Outcome::Saved(OpeningOrder {
            order,
            already_recorded: false,
        })),
        _ => Err(Error::Internal),
    }
}
