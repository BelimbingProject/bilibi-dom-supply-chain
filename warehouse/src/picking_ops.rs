//! Picking list lifecycle, confirmation and default picking location writes.
use crate::contributions::DEFAULT_PICKING_LOCATION_KEY;
use crate::picking_records::{self, change, header_json, line_json, HEADER};
use crate::picking_types::{
    ConfirmPickInput, ConfirmedSalesOrder, NewPickingList, NewPickingListLine, PickingList,
    PickingListChanges, PickingListLine, PickingStatus,
};
use crate::picking_validate::{self, ValidPickingLine};
use crate::validate::{self, Checks};
use crate::{Outcome, Refusal, Warehouse};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

macro_rules! refuse {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(reason) => return Ok(Outcome::Refused(reason)),
        }
    };
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn check_sales_order_allocation(
    so: &ConfirmedSalesOrder,
    prior_lines: &[PickingListLine],
    new_lines: &[ValidPickingLine],
) -> std::result::Result<(), Refusal> {
    let mut open_by_line: BTreeMap<i32, Decimal> = BTreeMap::new();
    for l in &so.lines {
        open_by_line.insert(l.line_number, l.ordered_quantity - l.allocated_quantity);
    }
    for old in prior_lines {
        if let Some(sol) = old.source_order_line_number {
            *open_by_line.entry(sol).or_default() += old.requested_quantity - old.short_quantity;
        }
    }
    let mut req_by_sol: BTreeMap<i32, Decimal> = BTreeMap::new();
    for vl in new_lines {
        if let Some(sol) = vl.source_order_line_number {
            *req_by_sol.entry(sol).or_default() += vl.requested_quantity;
        }
    }
    for (sol, req) in req_by_sol {
        let open = open_by_line
            .get(&sol)
            .copied()
            .unwrap_or(Decimal::ZERO)
            .max(Decimal::ZERO);
        if req > open {
            return Err(Refusal::OverAllocatedSalesOrder {
                line_number: sol,
                remaining: open,
            });
        }
    }
    Ok(())
}

pub(crate) async fn read_default_picking_location<C: GenericClient + Sync>(
    client: &C,
    service: &Warehouse,
    scope: &Scope,
    company: i64,
) -> Result<Option<String>> {
    let org = OrganisationId::new(company).map_err(|_| Error::Invalid)?;
    let resolved = service
        .settings
        .get(
            client,
            scope,
            Target::Company(org),
            DEFAULT_PICKING_LOCATION_KEY,
        )
        .await?;
    Ok(resolved
        .value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_uppercase))
}

pub(crate) async fn configure_default_picking_location(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    code: Option<&str>,
) -> Result<Outcome<Option<String>>> {
    let normalized = match code {
        None => None,
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => match validate::location_code("default_picking_location_code", raw, true) {
            Ok(value) => value,
            Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
        },
    };
    let org = OrganisationId::new(company).map_err(|_| Error::Invalid)?;
    let target = Target::Company(org);
    match &normalized {
        Some(code) => {
            service
                .settings
                .put(
                    tx,
                    scope,
                    target,
                    DEFAULT_PICKING_LOCATION_KEY,
                    serde_json::Value::String(code.clone()),
                )
                .await?;
        }
        None => {
            service
                .settings
                .delete(tx, scope, target, DEFAULT_PICKING_LOCATION_KEY)
                .await?;
        }
    }
    Ok(Outcome::Saved(normalized))
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    input: &NewPickingList,
) -> Result<Outcome<PickingList>> {
    let mut checks = Checks::default();
    let warehouse_location_code = checks
        .take(validate::location_code(
            "warehouse_location_code",
            &input.warehouse_location_code,
            true,
        ))
        .unwrap_or_default();
    let mut sales_order_number = checks.take(validate::text(
        "sales_order_number",
        &input.sales_order_number,
        64,
        false,
    ));
    let mut customer_kind = checks.take(validate::text(
        "customer_kind",
        &input.customer_kind,
        24,
        false,
    ));
    let mut customer_id = input.customer_id.filter(|id| *id > 0);
    let mut customer_code = checks.take(validate::text(
        "customer_code",
        &input.customer_code,
        64,
        false,
    ));
    let reference = checks.take(validate::text("reference", &input.reference, 100, false));
    let notes = checks.take(validate::text("notes", &input.notes, 1000, false));
    refuse!(checks.finish());

    let mut effective_lines: Vec<NewPickingListLine> = input.lines.clone();
    let sales_order_id = input.sales_order_id.filter(|id| *id > 0);
    let mut staged_so: Option<ConfirmedSalesOrder> = None;

    if let Some(so_id) = sales_order_id {
        if let Some(so) =
            picking_records::get_sales_order(tx.sql(), scope.tenant(), company, so_id).await?
        {
            if so.status != "confirmed" {
                return Ok(Outcome::Refused(Refusal::SalesOrderNotOpen));
            }
            if sales_order_number.is_none() {
                sales_order_number = Some(so.sales_order_number.clone());
            }
            if customer_kind.is_none() {
                customer_kind = so.customer_kind.clone();
            }
            if customer_id.is_none() {
                customer_id = so.customer_id;
            }
            if customer_code.is_none() {
                customer_code = so.customer_code.clone();
            }
            if effective_lines.is_empty() {
                for line in &so.lines {
                    let open = line.open_quantity();
                    if open > Decimal::ZERO {
                        effective_lines.push(NewPickingListLine {
                            source_order_line_number: Some(line.line_number),
                            product_id: line.product_id,
                            item_ref: line.item_ref.clone(),
                            description: line.description.clone().unwrap_or_default(),
                            unit: line.unit.clone(),
                            bin_code: String::new(),
                            pick_sequence: None,
                            requested_quantity: open.to_string(),
                        });
                    }
                }
                if effective_lines.is_empty() {
                    return Ok(Outcome::Refused(Refusal::SalesOrderNotOpen));
                }
            }
            staged_so = Some(so);
        } else if effective_lines.is_empty() {
            return Ok(Outcome::Refused(Refusal::SalesOrderNotFound));
        }
    }

    let valid_lines: Vec<ValidPickingLine> =
        refuse!(picking_validate::picking_lines(&effective_lines));
    if let Some(so) = &staged_so {
        refuse!(check_sales_order_allocation(so, &[], &valid_lines));
    }
    let scope_copy = scope.clone();

    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let imp = scope_copy.impersonator().map(|i| i.user());
                let tenant = scope_copy.tenant();
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_warehouse_picking_lists AS p \
                             (tenant_id,company_id,warehouse_location_code,\
                              sales_order_id,sales_order_number,customer_kind,customer_id,customer_code,\
                              reference,notes,created_by_user_id,created_by_impersonator_id) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING {HEADER}"
                        ),
                        &[
                            &tenant,
                            &company,
                            &warehouse_location_code,
                            &sales_order_id,
                            &sales_order_number,
                            &customer_kind,
                            &customer_id,
                            &customer_code,
                            &reference,
                            &notes,
                            &scope_copy.user(),
                            &imp,
                        ],
                    )
                    .await?;
                let list = picking_records::header(&row)?;
                let mut changes = vec![change(
                    "picking_list",
                    list.id,
                    json!({}),
                    header_json(&list),
                )];
                for line in &valid_lines {
                    let lrow = sql
                        .query_one(
                            "INSERT INTO supply_chain_warehouse_picking_list_lines \
                             (tenant_id,company_id,picking_list_id,line_number,source_order_line_number,\
                              product_id,item_ref,description,unit,bin_code,pick_sequence,requested_quantity) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &list.id,
                                &line.line_number,
                                &line.source_order_line_number,
                                &line.product_id,
                                &line.item_ref,
                                &line.description,
                                &line.unit,
                                &line.bin_code,
                                &line.pick_sequence,
                                &line.requested_quantity,
                            ],
                        )
                        .await?;
                    let lid: i64 = lrow.try_get(0)?;
                    changes.push(change(
                        "picking_list_line",
                        lid,
                        json!({}),
                        json!({
                            "picking_list_id": list.id,
                            "line_number": line.line_number,
                            "item_ref": line.item_ref,
                            "bin_code": line.bin_code,
                            "pick_sequence": line.pick_sequence,
                            "requested_quantity": line.requested_quantity.to_string(),
                        }),
                    ));
                }
                changes.push(
                    picking_records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        list.id,
                        None,
                        PickingStatus::Draft,
                        None,
                    )
                    .await?,
                );
                Ok((list.id, changes))
            })
        })
        .await?;

    let saved = picking_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &PickingListChanges,
) -> Result<Outcome<PickingList>> {
    let current = refuse!(picking_records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::PickingListNotFound));
    if current.status != PickingStatus::Draft {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "draft",
        }));
    }
    let mut checks = Checks::default();
    let warehouse_location_code = match &input.warehouse_location_code {
        Some(raw) => checks
            .take(validate::location_code(
                "warehouse_location_code",
                raw,
                true,
            ))
            .unwrap_or_default(),
        None => current.warehouse_location_code.clone(),
    };
    let reference = match &input.reference {
        Some(raw) => checks.take(validate::text("reference", raw, 100, false)),
        None => current.reference.clone(),
    };
    let notes = match &input.notes {
        Some(raw) => checks.take(validate::text("notes", raw, 1000, false)),
        None => current.notes.clone(),
    };
    refuse!(checks.finish());

    let new_lines: Option<Vec<ValidPickingLine>> = match &input.lines {
        Some(lines) => Some(refuse!(picking_validate::picking_lines(lines))),
        None => None,
    };
    if let (Some(so_id), Some(lines)) = (current.sales_order_id, &new_lines) {
        if let Some(so) =
            picking_records::get_sales_order(tx.sql(), scope.tenant(), company, so_id).await?
        {
            if so.status != "confirmed" {
                return Ok(Outcome::Refused(Refusal::SalesOrderNotOpen));
            }
            refuse!(check_sales_order_allocation(&so, &current.lines, lines));
        }
    }

    let tenant = scope.tenant();
    let old_snapshot = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_warehouse_picking_lists AS p SET \
                         warehouse_location_code=$4,reference=$5,notes=$6,\
                         rule_revision = rule_revision + 1, updated_at=now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                    ),
                    &[&tenant, &company, &id, &warehouse_location_code, &reference, &notes],
                )
                .await?;
            let updated = picking_records::header(&row)?;
            let mut changes = vec![change(
                "picking_list",
                id,
                header_json(&old_snapshot),
                header_json(&updated),
            )];
            if let Some(lines) = new_lines {
                for old in &old_snapshot.lines {
                    changes.push(change("picking_list_line", old.id, line_json(old), json!({})));
                }
                sql.execute(
                    "DELETE FROM supply_chain_warehouse_picking_list_lines \
                     WHERE tenant_id=$1 AND company_id=$2 AND picking_list_id=$3",
                    &[&tenant, &company, &id],
                )
                .await?;
                for line in &lines {
                    let lrow = sql
                        .query_one(
                            "INSERT INTO supply_chain_warehouse_picking_list_lines \
                             (tenant_id,company_id,picking_list_id,line_number,source_order_line_number,\
                              product_id,item_ref,description,unit,bin_code,pick_sequence,requested_quantity) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &id,
                                &line.line_number,
                                &line.source_order_line_number,
                                &line.product_id,
                                &line.item_ref,
                                &line.description,
                                &line.unit,
                                &line.bin_code,
                                &line.pick_sequence,
                                &line.requested_quantity,
                            ],
                        )
                        .await?;
                    let lid: i64 = lrow.try_get(0)?;
                    changes.push(change(
                        "picking_list_line",
                        lid,
                        json!({}),
                        json!({
                            "picking_list_id": id,
                            "line_number": line.line_number,
                            "item_ref": line.item_ref,
                            "bin_code": line.bin_code,
                            "pick_sequence": line.pick_sequence,
                            "requested_quantity": line.requested_quantity.to_string(),
                        }),
                    ));
                }
            }
            Ok(((), changes))
        })
    })
    .await?;

    let saved = picking_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn confirm_pick(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &ConfirmPickInput,
) -> Result<Outcome<PickingList>> {
    let current = refuse!(picking_records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::PickingListNotFound));
    if !current.status.can_pick() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "picked",
        }));
    }
    let total_remaining: Decimal = current.lines.iter().map(|l| l.remaining_quantity()).sum();
    if total_remaining <= Decimal::ZERO {
        return Ok(Outcome::Refused(Refusal::NothingToPick));
    }

    let valid = refuse!(picking_validate::confirm_pick(&current, input));
    let mut picked_delta: BTreeMap<i64, Decimal> = BTreeMap::new();
    for alloc in &valid.allocations {
        *picked_delta.entry(alloc.target_id).or_default() += alloc.quantity;
    }
    let mut short_delta: BTreeMap<i64, (Decimal, String)> = BTreeMap::new();
    for sp in &valid.short_picks {
        let entry = short_delta
            .entry(sp.picking_list_line_id)
            .or_insert_with(|| (Decimal::ZERO, String::new()));
        entry.0 += sp.short_quantity;
        if entry.1.is_empty() {
            entry.1 = sp.reason.clone();
        } else {
            entry.1.push_str("; ");
            entry.1.push_str(&sp.reason);
        }
    }

    let mut all_resolved = true;
    for line in &current.lines {
        let p = line.picked_quantity + picked_delta.get(&line.id).copied().unwrap_or(Decimal::ZERO);
        let s = line.short_quantity
            + short_delta
                .get(&line.id)
                .map(|(q, _)| *q)
                .unwrap_or(Decimal::ZERO);
        if p + s < line.requested_quantity {
            all_resolved = false;
            break;
        }
    }
    let next_status = if all_resolved {
        PickingStatus::Picked
    } else {
        PickingStatus::InProgress
    };
    let all_allocs_packed = next_status == PickingStatus::Picked
        && valid.allocations.is_empty()
        && !current.allocations.is_empty()
        && current
            .allocations
            .iter()
            .all(|a| a.unpacked_quantity() <= Decimal::ZERO);
    let mark_picking_packed = if all_allocs_packed {
        let open_draft_packings: i64 = tx
            .sql()
            .query_one(
                "SELECT count(*) FROM supply_chain_warehouse_packing_lists \
                 WHERE tenant_id=$1 AND company_id=$2 AND picking_list_id=$3 AND status='draft'",
                &[&scope.tenant(), &company, &id],
            )
            .await?
            .try_get(0)?;
        open_draft_packings == 0
    } else {
        false
    };
    let next_pick_number: i32 = current
        .allocations
        .iter()
        .map(|a| a.pick_number)
        .max()
        .unwrap_or(0)
        + 1;

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let imp = scope_copy.impersonator().map(|i| i.user());
            let tenant = scope_copy.tenant();
            let mut changes = Vec::new();
            for alloc in &valid.allocations {
                let arow = sql
                    .query_one(
                        "INSERT INTO supply_chain_warehouse_picking_allocations \
                         (tenant_id,company_id,picking_list_id,picking_list_line_id,\
                          pick_number,line_number,item_ref,unit,lot_code,picked_quantity,\
                          picked_by_user_id,picked_by_impersonator_id) \
                         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id",
                        &[
                            &tenant,
                            &company,
                            &id,
                            &alloc.target_id,
                            &next_pick_number,
                            &alloc.line_number,
                            &alloc.item_ref,
                            &alloc.unit,
                            &alloc.lot_code,
                            &alloc.quantity,
                            &scope_copy.user(),
                            &imp,
                        ],
                    )
                    .await?;
                let aid: i64 = arow.try_get(0)?;
                changes.push(change(
                    "picking_allocation",
                    aid,
                    json!({}),
                    json!({
                        "picking_list_id": id,
                        "picking_list_line_id": alloc.target_id,
                        "pick_number": next_pick_number,
                        "item_ref": alloc.item_ref,
                        "lot_code": alloc.lot_code,
                        "picked_quantity": alloc.quantity.to_string(),
                    }),
                ));
            }

            for old_line in &old_snapshot.lines {
                let p_add = picked_delta
                    .get(&old_line.id)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let s_entry = short_delta.get(&old_line.id);
                if p_add == Decimal::ZERO && s_entry.is_none() {
                    continue;
                }
                let s_add = s_entry.map(|(q, _)| *q).unwrap_or(Decimal::ZERO);
                let new_reason = match (&old_line.short_reason, s_entry) {
                    (Some(existing), Some((_, added))) => {
                        Some(truncate_chars(&format!("{existing}; {added}"), 500))
                    }
                    (None, Some((_, added))) => Some(truncate_chars(added, 500)),
                    (existing, None) => existing.clone(),
                };
                sql.execute(
                    "UPDATE supply_chain_warehouse_picking_list_lines \
                     SET picked_quantity = picked_quantity + $4, \
                         short_quantity = short_quantity + $5, \
                         short_reason = $6 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company, &old_line.id, &p_add, &s_add, &new_reason],
                )
                .await?;
                let mut new_line = old_line.clone();
                new_line.picked_quantity += p_add;
                new_line.short_quantity += s_add;
                new_line.short_reason = new_reason;
                changes.push(change(
                    "picking_list_line",
                    old_line.id,
                    line_json(old_line),
                    line_json(&new_line),
                ));
            }

            let next_str = next_status.as_str();
            let set_picked_at = next_status == PickingStatus::Picked;
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_warehouse_picking_lists AS p SET \
                         status=$4, \
                         picked_at = CASE WHEN $5 THEN COALESCE(picked_at, clock_timestamp()) ELSE picked_at END, \
                         rule_revision = rule_revision + 1, updated_at=now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                    ),
                    &[&tenant, &company, &id, &next_str, &set_picked_at],
                )
                .await?;
            let updated = picking_records::header(&row)?;
            changes.push(change(
                "picking_list",
                id,
                header_json(&old_snapshot),
                header_json(&updated),
            ));
            let note = if valid.short_picks.is_empty() {
                format!("Pick #{next_pick_number}")
            } else {
                format!("Pick #{next_pick_number} (includes short pick)")
            };
            changes.push(
                picking_records::insert_event(
                    sql,
                    &scope_copy,
                    company,
                    id,
                    Some(old_snapshot.status),
                    next_status,
                    Some(&note),
                )
                .await?,
            );
            if mark_picking_packed {
                let packed_row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_warehouse_picking_lists AS p SET \
                             status='packed', packed_at=clock_timestamp(), \
                             rule_revision = rule_revision + 1, updated_at=now() \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                        ),
                        &[&tenant, &company, &id],
                    )
                    .await?;
                let packed_updated = picking_records::header(&packed_row)?;
                changes.push(change(
                    "picking_list",
                    id,
                    header_json(&updated),
                    header_json(&packed_updated),
                ));
                changes.push(
                    picking_records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        id,
                        Some(PickingStatus::Picked),
                        PickingStatus::Packed,
                        Some("All picked allocations already packed"),
                    )
                    .await?,
                );
            }
            Ok(((), changes))
        })
    })
    .await?;

    let saved = picking_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    reason: &str,
) -> Result<Outcome<PickingList>> {
    let current = refuse!(picking_records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::PickingListNotFound));
    if !current.status.can_cancel() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "cancelled",
        }));
    }
    let reason = match validate::text("reason", reason, 500, true) {
        Ok(Some(text)) => text,
        Ok(None) => {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![
                crate::FieldError::new("reason", "can't be blank"),
            ])))
        }
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let active_packing: i64 = tx
        .sql()
        .query_one(
            "SELECT count(*) FROM supply_chain_warehouse_packing_lists \
             WHERE tenant_id=$1 AND company_id=$2 AND picking_list_id=$3 AND status <> 'cancelled'",
            &[&scope.tenant(), &company, &id],
        )
        .await?
        .try_get(0)?;
    if active_packing > 0 {
        return Ok(Outcome::Refused(Refusal::ActivePackingListExists));
    }

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let imp = scope_copy.impersonator().map(|i| i.user());
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_warehouse_picking_lists AS p SET \
                         status='cancelled', cancel_reason=$4, \
                         cancelled_by_user_id=$5, cancelled_by_impersonator_id=$6, \
                         cancelled_at=clock_timestamp(), rule_revision = rule_revision + 1, updated_at=now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {HEADER}"
                    ),
                    &[
                        &scope_copy.tenant(),
                        &company,
                        &id,
                        &reason,
                        &scope_copy.user(),
                        &imp,
                    ],
                )
                .await?;
            let updated = picking_records::header(&row)?;
            let mut changes = vec![change(
                "picking_list",
                id,
                header_json(&old_snapshot),
                header_json(&updated),
            )];
            changes.push(
                picking_records::insert_event(
                    sql,
                    &scope_copy,
                    company,
                    id,
                    Some(old_snapshot.status),
                    PickingStatus::Cancelled,
                    Some(&reason),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;

    let saved = picking_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}
