//! Draft purchase order edits (`Purchasing::update_order` and its preview).
use super::{check_custom_fields, refuse};
use crate::orders::{
    active_supplier, currency_code, delete_draft_charges, delete_draft_lines, insert_charges,
    insert_lines, locked, mark_charge_currencies, require_status, saved, update_header,
    validate_charges, validate_lines, Amendable, ValidCharge, ValidLine,
};
use crate::validate::Checks;
use crate::{FieldError, Order, OrderChanges, OrderStatus, Outcome, Refusal};
use bilibi_database::{MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::Value;
use tokio_postgres::GenericClient;

pub(crate) struct PreparedOrderUpdate {
    pub(crate) supplier_id: i64,
    pub(crate) currency_code: String,
    pub(crate) header: Amendable,
    pub(crate) lines: Option<Vec<ValidLine>>,
    pub(crate) charges: Option<Vec<ValidCharge>>,
    pub(crate) stored: Value,
}

pub(crate) async fn prepare_update(
    client: &(impl GenericClient + Sync),
    lock: Option<&tokio_postgres::Transaction<'_>>,
    scope: &Scope,
    company_id: i64,
    current: &Order,
    input: &OrderChanges,
) -> Result<std::result::Result<PreparedOrderUpdate, Refusal>> {
    let tenant = scope.tenant();
    if let Err(refusal) = require_status(current, &[OrderStatus::Draft], "draft") {
        return Ok(Err(refusal));
    }
    // The supplier the draft will name, given or kept, is still active.
    let supplier_id = input.supplier_id.unwrap_or(current.supplier_id);
    if let Err(refusal) = active_supplier(client, tenant, company_id, supplier_id).await? {
        return Ok(Err(refusal));
    }
    let mut checks = Checks::default();
    let currency_code = match &input.currency_code {
        Some(value) => checks.take(currency_code(value)),
        None => current.currency_code.clone(),
    };
    // A billed quantity was billed by this supplier in this currency. An
    // empty currency was already refused as not a code.
    if current
        .lines
        .iter()
        .any(|line| !line.already_billed_quantity.is_zero())
    {
        for (field, changed) in [
            ("supplier_id", supplier_id != current.supplier_id),
            (
                "currency_code",
                !currency_code.is_empty() && currency_code != current.currency_code,
            ),
        ] {
            if changed {
                checks.take(Err::<(), _>(FieldError::new(
                    field,
                    "cannot change because the supplier has already billed this order",
                )));
            }
        }
    }
    let mut amendable = Amendable::of(current);
    amendable.apply(
        &mut checks,
        input.reference.as_deref(),
        input.notes.as_deref(),
        input.expected_on.as_deref(),
        input.deliver_to.as_deref(),
    );
    let ask = (supplier_id > 0 && currency_code.len() == 3).then_some(crate::prices::PriceAsk {
        supplier_id,
        currency_code: &currency_code,
        on: amendable.expected_on.as_deref(),
    });
    let mut valid_lines = match &input.lines {
        Some(lines) => Some(
            validate_lines(
                client,
                tenant,
                company_id,
                &mut checks,
                lines,
                crate::orders::LineSource::Replacement(&current.lines),
                ask,
            )
            .await?,
        ),
        None => None,
    };
    // The editor resubmits all lines even for an address-only edit. Keep
    // the original price source only while the facts it priced still match.
    if supplier_id == current.supplier_id
        && currency_code == current.currency_code
        && amendable.expected_on == current.expected_on
    {
        for (line, old) in valid_lines.iter_mut().flatten().zip(&current.lines) {
            if line.price_agreement_id.is_none()
                && line.same_goods_as(old)
                && line.quantity == old.quantity
                && line.unit_price == old.unit_price
            {
                line.price_agreement_id = old.price_agreement_id;
            }
        }
    }
    let valid_charges = match &input.charges {
        Some(charges) => Some(
            validate_charges(
                client,
                scope,
                company_id,
                &mut checks,
                charges,
                &currency_code,
            )
            .await?,
        ),
        None => None,
    };
    let stored = check_custom_fields(
        client,
        lock,
        scope,
        &mut checks,
        &input.custom_fields,
        &current.custom_fields,
    )
    .await?;
    if let Err(errors) = checks.finish() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    Ok(Ok(PreparedOrderUpdate {
        supplier_id,
        currency_code,
        header: amendable,
        lines: valid_lines,
        charges: valid_charges,
        stored,
    }))
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: i64,
    input: &OrderChanges,
) -> Result<Outcome<Order>> {
    let tenant = scope.tenant();
    let current = refuse!(locked(tx, scope, company_id, order_id).await?);
    let PreparedOrderUpdate {
        supplier_id,
        currency_code,
        header: amendable,
        lines: valid_lines,
        charges: valid_charges,
        stored,
    } = refuse!(
        prepare_update(tx.sql(), Some(tx.sql()), scope, company_id, &current, input).await?
    );
    if let Some(charges) = &valid_charges {
        refuse!(mark_charge_currencies(tx, scope, charges).await?);
    }
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::new();
            update_header(
                sql,
                company_id,
                &current,
                supplier_id,
                &currency_code,
                &amendable,
                current.amendment_count,
                &stored,
                &mut changes,
            )
            .await?;
            if let Some(valid_lines) = valid_lines {
                delete_draft_lines(sql, &current, &mut changes).await?;
                insert_lines(
                    sql,
                    tenant,
                    company_id,
                    current.id,
                    None,
                    &valid_lines,
                    &mut changes,
                )
                .await?;
            }
            if let Some(valid_charges) = valid_charges {
                delete_draft_charges(sql, &current, &mut changes).await?;
                insert_charges(
                    sql,
                    tenant,
                    company_id,
                    current.id,
                    &valid_charges,
                    &mut changes,
                )
                .await?;
            }
            Ok(((), changes))
        })
    })
    .await?;
    saved(tx, scope, company_id, order_id).await
}
