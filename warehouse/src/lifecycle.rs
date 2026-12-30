//! Private lifecycle writes for SupplyChain.Warehouse: settings, create,
//! update, cancel and short-close. Shipment and receipt fulfillment live in `fulfill`.
use crate::contributions::{location_valid, IN_TRANSIT_LOCATION_KEY};
use crate::events;
use crate::records::{self, change, header_json, HEADER};
use crate::validate::{self, Checks, ValidOrderLine};
use crate::{
    FieldError, NewTransferOrder, Outcome, Refusal, TransferOrder, TransferOrderChanges,
    TransferStatus, Warehouse,
};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};

macro_rules! refuse {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(reason) => return Ok(Outcome::Refused(reason)),
        }
    };
}

fn company_target(company: i64) -> Result<Target> {
    OrganisationId::new(company)
        .map(Target::Company)
        .map_err(|_| Error::NotFound)
}

pub(crate) async fn read_in_transit_location(
    client: &dyn bilibi_tenancy::ReadClient,
    service: &Warehouse,
    scope: &Scope,
    company: i64,
) -> Result<Option<String>> {
    let resolved = service
        .settings
        .get(
            client,
            scope,
            company_target(company)?,
            IN_TRANSIT_LOCATION_KEY,
        )
        .await?;
    Ok(resolved
        .value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

pub(crate) async fn configure_in_transit_location(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    code: Option<&str>,
) -> Result<Outcome<Option<String>>> {
    let normalized = code
        .map(|value| value.trim().to_uppercase())
        .filter(|value| !value.is_empty());
    let value = match &normalized {
        Some(c) => Value::String(c.clone()),
        None => Value::Null,
    };
    if !location_valid(&value) {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "in_transit_location_code",
            "must be 1 to 64 characters",
        )])));
    }
    let target = company_target(company)?;
    if value.is_null() {
        service
            .settings
            .delete(tx, scope, target, IN_TRANSIT_LOCATION_KEY)
            .await?;
    } else {
        service
            .settings
            .put(tx, scope, target, IN_TRANSIT_LOCATION_KEY, value)
            .await?;
    }
    let saved = read_in_transit_location(tx.sql(), service, scope, company).await?;
    Ok(Outcome::Saved(saved))
}

struct CheckedHeader {
    source_location_code: String,
    destination_location_code: String,
    in_transit_location_code: Option<String>,
    expected_ship_on: Option<String>,
    expected_receive_on: Option<String>,
    reference: Option<String>,
    notes: Option<String>,
}

fn check_header(
    source_raw: &str,
    dest_raw: &str,
    in_transit_raw: &str,
    expected_ship_on: Option<&str>,
    expected_receive_on: Option<&str>,
    reference_raw: &str,
    notes_raw: &str,
) -> std::result::Result<CheckedHeader, Refusal> {
    let mut checks = Checks::default();
    let source_location_code = checks
        .take(validate::location_code(
            "source_location_code",
            source_raw,
            true,
        ))
        .unwrap_or_default();
    let destination_location_code = checks
        .take(validate::location_code(
            "destination_location_code",
            dest_raw,
            true,
        ))
        .unwrap_or_default();
    let in_transit_location_code = checks.take(validate::location_code(
        "in_transit_location_code",
        in_transit_raw,
        false,
    ));
    let expected_ship_on = checks.take(validate::optional_date(
        "expected_ship_on",
        expected_ship_on,
    ));
    let expected_receive_on = checks.take(validate::optional_date(
        "expected_receive_on",
        expected_receive_on,
    ));
    let reference = checks.take(validate::text("reference", reference_raw, 100, false));
    let notes = checks.take(validate::text("notes", notes_raw, 1000, false));

    if !source_location_code.is_empty() && source_location_code == destination_location_code {
        checks.push(FieldError::new(
            "destination_location_code",
            "must differ from source location",
        ));
    }
    if let Some(in_transit) = &in_transit_location_code {
        if in_transit == &source_location_code || in_transit == &destination_location_code {
            checks.push(FieldError::new(
                "in_transit_location_code",
                "must differ from both source and destination locations",
            ));
        }
    }
    if let (Some(ship), Some(recv)) = (&expected_ship_on, &expected_receive_on) {
        if recv < ship {
            checks.push(FieldError::new(
                "expected_receive_on",
                "cannot be earlier than expected ship date",
            ));
        }
    }
    checks.finish()?;
    Ok(CheckedHeader {
        source_location_code,
        destination_location_code,
        in_transit_location_code,
        expected_ship_on,
        expected_receive_on,
        reference,
        notes,
    })
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    input: &NewTransferOrder,
) -> Result<Outcome<TransferOrder>> {
    let header = refuse!(check_header(
        &input.source_location_code,
        &input.destination_location_code,
        &input.in_transit_location_code,
        input.expected_ship_on.as_deref(),
        input.expected_receive_on.as_deref(),
        &input.reference,
        &input.notes,
    ));
    let lines: Vec<ValidOrderLine> = refuse!(validate::order_lines(&input.lines));
    let scope_copy = scope.clone();
    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let imp = scope_copy.impersonator().map(|i| i.user());
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_warehouse_transfer_orders AS o \
                             (tenant_id,company_id,source_location_code,destination_location_code,\
                              in_transit_location_code,expected_ship_on,expected_receive_on,\
                              reference,notes,created_by_user_id,created_by_impersonator_id) \
                             VALUES($1,$2,$3,$4,$5,$6::text::date,$7::text::date,$8,$9,$10,$11) \
                             RETURNING {HEADER}"
                        ),
                        &[
                            &scope_copy.tenant(),
                            &company,
                            &header.source_location_code,
                            &header.destination_location_code,
                            &header.in_transit_location_code,
                            &header.expected_ship_on,
                            &header.expected_receive_on,
                            &header.reference,
                            &header.notes,
                            &scope_copy.user(),
                            &imp,
                        ],
                    )
                    .await?;
                let order = records::header(&row)?;
                let mut changes = vec![change(
                    "transfer_order",
                    order.id,
                    json!({}),
                    header_json(&order),
                )];
                records::insert_lines(
                    sql,
                    scope_copy.tenant(),
                    company,
                    order.id,
                    &lines,
                    &mut changes,
                )
                .await?;
                changes.push(
                    records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        order.id,
                        None,
                        TransferStatus::Draft,
                        None,
                    )
                    .await?,
                );
                Ok((order.id, changes))
            })
        })
        .await?;
    Ok(Outcome::Saved(
        records::get(tx.sql(), tx.context().tenant, company, id, true)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &TransferOrderChanges,
) -> Result<Outcome<TransferOrder>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::OrderNotFound));
    if current.status != TransferStatus::Draft {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "draft",
        }));
    }
    let ship_date = match &input.expected_ship_on {
        Some(raw) => Some(raw.as_str()),
        None => current.expected_ship_on.as_deref(),
    };
    let recv_date = match &input.expected_receive_on {
        Some(raw) => Some(raw.as_str()),
        None => current.expected_receive_on.as_deref(),
    };
    let header = refuse!(check_header(
        input
            .source_location_code
            .as_deref()
            .unwrap_or(&current.source_location_code),
        input
            .destination_location_code
            .as_deref()
            .unwrap_or(&current.destination_location_code),
        input
            .in_transit_location_code
            .as_deref()
            .unwrap_or(current.in_transit_location_code.as_deref().unwrap_or("")),
        ship_date,
        recv_date,
        input
            .reference
            .as_deref()
            .unwrap_or(current.reference.as_deref().unwrap_or("")),
        input
            .notes
            .as_deref()
            .unwrap_or(current.notes.as_deref().unwrap_or("")),
    ));
    let lines = match &input.lines {
        Some(raw) => Some(refuse!(validate::order_lines(raw))),
        None => None,
    };
    let tenant = scope.tenant();
    let old_snapshot = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_warehouse_transfer_orders AS o SET \
                         source_location_code=$4, destination_location_code=$5, \
                         in_transit_location_code=$6, expected_ship_on=$7::text::date, \
                         expected_receive_on=$8::text::date, reference=$9, notes=$10, \
                         rule_revision = rule_revision + 1, updated_at = now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                    ),
                    &[
                        &tenant,
                        &company,
                        &id,
                        &header.source_location_code,
                        &header.destination_location_code,
                        &header.in_transit_location_code,
                        &header.expected_ship_on,
                        &header.expected_receive_on,
                        &header.reference,
                        &header.notes,
                    ],
                )
                .await?;
            let updated = records::header(&row)?;
            let mut changes = vec![change(
                "transfer_order",
                id,
                header_json(&old_snapshot),
                header_json(&updated),
            )];
            if let Some(lines) = lines {
                records::replace_lines(sql, tenant, company, &old_snapshot, &lines, &mut changes)
                    .await?;
            }
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        records::get(tx.sql(), tenant, company, id, true)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    reason_raw: &str,
) -> Result<Outcome<TransferOrder>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::OrderNotFound));
    if !current.status.can_cancel() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "cancelled",
        }));
    }
    let reason = refuse!(
        validate::text("reason", reason_raw, 500, true).map_err(|e| Refusal::Invalid(vec![e]))
    )
    .unwrap_or_default();
    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    let reason_copy = reason.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let imp = scope_copy.impersonator().map(|i| i.user());
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_warehouse_transfer_orders AS o SET \
                         status='cancelled', cancel_reason=$4, \
                         cancelled_by_user_id=$5, cancelled_by_impersonator_id=$6, \
                         cancelled_at=clock_timestamp(), rule_revision = rule_revision + 1, \
                         updated_at=now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                    ),
                    &[
                        &scope_copy.tenant(),
                        &company,
                        &id,
                        &reason_copy,
                        &scope_copy.user(),
                        &imp,
                    ],
                )
                .await?;
            let updated = records::header(&row)?;
            let mut changes = vec![change(
                "transfer_order",
                id,
                header_json(&old_snapshot),
                header_json(&updated),
            )];
            changes.push(
                records::insert_event(
                    sql,
                    &scope_copy,
                    company,
                    id,
                    Some(old_snapshot.status),
                    TransferStatus::Cancelled,
                    Some(&reason_copy),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;
    Ok(Outcome::Saved(
        records::get(tx.sql(), tx.context().tenant, company, id, true)
            .await?
            .ok_or(Error::Internal)?,
    ))
}

pub(crate) async fn close(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    reason_raw: &str,
) -> Result<Outcome<TransferOrder>> {
    let current = refuse!(records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::OrderNotFound));
    if !current.status.can_close() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "closed",
        }));
    }
    let reason = refuse!(
        validate::text("reason", reason_raw, 500, true).map_err(|e| Refusal::Invalid(vec![e]))
    )
    .unwrap_or_default();

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    let reason_copy = reason.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let imp = scope_copy.impersonator().map(|i| i.user());
            let tenant = scope_copy.tenant();
            let mut changes = Vec::new();
            for shipment in &old_snapshot.shipments {
                for sline in &shipment.lines {
                    let variance = sline.in_transit_quantity();
                    if variance > Decimal::ZERO {
                        sql.execute(
                            "UPDATE supply_chain_warehouse_transfer_shipment_lines \
                             SET transit_variance_quantity = transit_variance_quantity + $4 \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                            &[&tenant, &company, &sline.id, &variance],
                        )
                        .await?;
                        changes.push(change(
                            "transfer_shipment_line",
                            sline.id,
                            json!({"transit_variance_quantity": sline.transit_variance_quantity.to_string()}),
                            json!({"transit_variance_quantity": (sline.transit_variance_quantity + variance).to_string()}),
                        ));
                    }
                }
            }
            for oline in &old_snapshot.lines {
                let variance = oline.in_transit_quantity();
                if variance > Decimal::ZERO {
                    sql.execute(
                        "UPDATE supply_chain_warehouse_transfer_order_lines \
                         SET transit_variance_quantity = transit_variance_quantity + $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, &oline.id, &variance],
                    )
                    .await?;
                    let mut new_line = oline.clone();
                    new_line.transit_variance_quantity += variance;
                    changes.push(change(
                        "transfer_order_line",
                        oline.id,
                        records::order_line_json(old_snapshot.id, oline),
                        records::order_line_json(old_snapshot.id, &new_line),
                    ));
                }
            }
            let orow = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_warehouse_transfer_orders AS o SET \
                         status='closed', close_reason=$4, \
                         closed_by_user_id=$5, closed_by_impersonator_id=$6, \
                         closed_at=clock_timestamp(), rule_revision = rule_revision + 1, \
                         updated_at=now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                    ),
                    &[
                        &tenant,
                        &company,
                        &id,
                        &reason_copy,
                        &scope_copy.user(),
                        &imp,
                    ],
                )
                .await?;
            let updated = records::header(&orow)?;
            changes.push(change(
                "transfer_order",
                id,
                header_json(&old_snapshot),
                header_json(&updated),
            ));
            changes.push(
                records::insert_event(
                    sql,
                    &scope_copy,
                    company,
                    id,
                    Some(old_snapshot.status),
                    TransferStatus::Closed,
                    Some(&reason_copy),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;

    let saved = records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    events::publish_close(service, tx, &saved).await?;
    Ok(Outcome::Saved(saved))
}
