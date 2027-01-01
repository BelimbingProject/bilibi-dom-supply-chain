//! Packing list lifecycle: create, edit draft, complete (emitting durable v1 event), and cancel.
use crate::delivery_drafts::{claimed_delivery_ids, DeliveryDraftLookup};
use crate::events;
use crate::packing_records::{self, change, header_json};
use crate::picking_records;
use crate::picking_types::{
    NewPackingList, PackingList, PackingListChanges, PackingStatus, PickingStatus,
};
use crate::picking_validate::{self, ValidPackage};
use crate::validate::{self, Checks};
use crate::{Outcome, Refusal, Warehouse};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::BTreeMap;

macro_rules! refuse {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(reason) => return Ok(Outcome::Refused(reason)),
        }
    };
}

async fn resolve_matched_delivery(
    service: &Warehouse,
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    sales_order_id: Option<i64>,
    requested: Option<i64>,
    exclude_packing_id: Option<i64>,
) -> Result<std::result::Result<(Option<i64>, Option<String>), Refusal>> {
    let Some(did) = requested else {
        return Ok(Ok((None, None)));
    };
    if did <= 0 {
        return Ok(Err(Refusal::Invalid(vec![crate::FieldError::new(
            "matched_delivery_id",
            "must be a positive integer",
        )])));
    }
    let Some(so_id) = sales_order_id else {
        return Ok(Err(Refusal::DeliveryDraftNotFound));
    };
    let claimed =
        claimed_delivery_ids(tx.sql().into(), scope.tenant(), company, exclude_packing_id).await?;
    if claimed.contains(&did) {
        let number: Option<String> = tx
            .sql()
            .query_opt(
                "SELECT matched_delivery_number \
                 FROM supply_chain_warehouse_packing_lists \
                 WHERE tenant_id=$1 AND company_id=$2 AND matched_delivery_id=$3 \
                   AND status <> 'cancelled' \
                   AND ($4::bigint IS NULL OR id <> $4) \
                 LIMIT 1",
                &[&scope.tenant(), &company, &did, &exclude_packing_id],
            )
            .await?
            .and_then(|row| row.try_get::<_, Option<String>>(0).ok().flatten());
        let delivery_number = number
            .map(|n| if n.starts_with('#') { n } else { format!("#{n}") })
            .unwrap_or_else(|| format!("#{did}"));
        return Ok(Err(Refusal::DeliveryDraftAlreadyMatched { delivery_number }));
    }
    match service
        .delivery_drafts_for(tx.sql().into(), scope, company, so_id, exclude_packing_id)
        .await?
    {
        DeliveryDraftLookup::Unavailable => Ok(Err(Refusal::DeliveryDraftUnavailable)),
        DeliveryDraftLookup::Available(drafts) => {
            let Some(draft) = drafts.into_iter().find(|d| d.id == did) else {
                return Ok(Err(Refusal::DeliveryDraftNotFound));
            };
            Ok(Ok((Some(draft.id), draft.normalized_number())))
        }
    }
}

pub(crate) async fn create(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    input: &NewPackingList,
) -> Result<Outcome<PackingList>> {
    let picking = refuse!(
        picking_records::locked(tx, scope, company, input.picking_list_id)
            .await?
            .ok_or(Refusal::PickingListNotFound)
    );
    if !picking.status.can_pack() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: picking.status.as_str(),
            target: "packed",
        }));
    }
    if !picking
        .allocations
        .iter()
        .any(|a| a.unpacked_quantity() > Decimal::ZERO)
    {
        return Ok(Outcome::Refused(Refusal::NothingToPack));
    }

    let mut checks = Checks::default();
    let ship_to = checks.take(validate::multiline_text(
        "ship_to",
        &input.ship_to,
        500,
        false,
    ));
    let reference = checks.take(validate::text("reference", &input.reference, 100, false));
    let notes = checks.take(validate::text("notes", &input.notes, 1000, false));
    refuse!(checks.finish());

    let (matched_delivery_id, matched_delivery_number) = refuse!(
        resolve_matched_delivery(
            service,
            tx,
            scope,
            company,
            picking.sales_order_id,
            input.matched_delivery_id,
            None,
        )
        .await?
    );

    let valid_packages: Vec<ValidPackage> = refuse!(picking_validate::packing_packages(
        &picking.allocations,
        &BTreeMap::new(),
        &input.packages,
    ));

    let mut reserve_by_alloc: BTreeMap<i64, Decimal> = BTreeMap::new();
    for pkg in &valid_packages {
        for line in &pkg.lines {
            *reserve_by_alloc
                .entry(line.picking_allocation_id)
                .or_default() += line.quantity;
        }
    }

    let scope_copy = scope.clone();
    let picking_copy = picking.clone();
    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let imp = scope_copy.impersonator().map(|i| i.user());
                let tenant = scope_copy.tenant();
                let row = sql
                    .query_one(
                        "INSERT INTO supply_chain_warehouse_packing_lists \
                         (tenant_id,company_id,picking_list_id,warehouse_location_code,\
                          sales_order_id,sales_order_number,customer_kind,customer_id,customer_code,\
                          ship_to,reference,notes,matched_delivery_id,matched_delivery_number,\
                          created_by_user_id,created_by_impersonator_id) \
                         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) \
                         RETURNING id,packing_number",
                        &[
                            &tenant,
                            &company,
                            &picking_copy.id,
                            &picking_copy.warehouse_location_code,
                            &picking_copy.sales_order_id,
                            &picking_copy.sales_order_number,
                            &picking_copy.customer_kind,
                            &picking_copy.customer_id,
                            &picking_copy.customer_code,
                            &ship_to,
                            &reference,
                            &notes,
                            &matched_delivery_id,
                            &matched_delivery_number,
                            &scope_copy.user(),
                            &imp,
                        ],
                    )
                    .await?;
                let id: i64 = row.try_get("id")?;
                let packing_number: i64 = row.try_get("packing_number")?;
                let mut changes = vec![change(
                    "packing_list",
                    id,
                    json!({}),
                    json!({
                        "packing_number": packing_number,
                        "picking_list_id": picking_copy.id,
                        "status": "draft",
                        "warehouse_location_code": picking_copy.warehouse_location_code,
                        "sales_order_number": picking_copy.sales_order_number,
                        "ship_to": ship_to,
                        "reference": reference,
                        "matched_delivery_id": matched_delivery_id,
                        "matched_delivery_number": matched_delivery_number,
                    }),
                )];
                insert_packages(sql, tenant, company, id, &valid_packages, &mut changes).await?;
                for (alloc_id, delta) in &reserve_by_alloc {
                    sql.execute(
                        "UPDATE supply_chain_warehouse_picking_allocations \
                         SET packed_quantity = packed_quantity + $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, alloc_id, delta],
                    )
                    .await?;
                }
                changes.push(
                    packing_records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        id,
                        None,
                        PackingStatus::Draft,
                        None,
                    )
                    .await?,
                );
                Ok((id, changes))
            })
        })
        .await?;

    let saved = packing_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn update(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    input: &PackingListChanges,
) -> Result<Outcome<PackingList>> {
    let current = refuse!(packing_records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::PackingListNotFound));
    if !current.status.can_edit() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "draft",
        }));
    }
    let picking = picking_records::locked(tx, scope, company, current.picking_list_id)
        .await?
        .ok_or(Error::Internal)?;

    let mut checks = Checks::default();
    let ship_to = match &input.ship_to {
        Some(raw) => checks.take(validate::multiline_text("ship_to", raw, 500, false)),
        None => current.ship_to.clone(),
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

    let (matched_delivery_id, matched_delivery_number) = match input.matched_delivery_id {
        None => (
            current.matched_delivery_id,
            current.matched_delivery_number.clone(),
        ),
        Some(requested) => refuse!(
            resolve_matched_delivery(
                service,
                tx,
                scope,
                company,
                picking.sales_order_id,
                requested,
                Some(id),
            )
            .await?
        ),
    };

    let mut released_by_alloc: BTreeMap<i64, Decimal> = BTreeMap::new();
    for pkg in &current.packages {
        for line in &pkg.lines {
            *released_by_alloc
                .entry(line.picking_allocation_id)
                .or_default() += line.quantity;
        }
    }

    let new_packages: Option<Vec<ValidPackage>> = match &input.packages {
        Some(pkgs) => Some(refuse!(picking_validate::packing_packages(
            &picking.allocations,
            &released_by_alloc,
            pkgs,
        ))),
        None => None,
    };

    let mut new_reserve_by_alloc: BTreeMap<i64, Decimal> = BTreeMap::new();
    if let Some(pkgs) = &new_packages {
        for pkg in pkgs {
            for line in &pkg.lines {
                *new_reserve_by_alloc
                    .entry(line.picking_allocation_id)
                    .or_default() += line.quantity;
            }
        }
    }

    let tenant = scope.tenant();
    let old_snapshot = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            sql.execute(
                "UPDATE supply_chain_warehouse_packing_lists \
                 SET ship_to=$4,reference=$5,notes=$6,\
                     matched_delivery_id=$7,matched_delivery_number=$8,\
                     rule_revision = rule_revision + 1, updated_at=now() \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[
                    &tenant,
                    &company,
                    &id,
                    &ship_to,
                    &reference,
                    &notes,
                    &matched_delivery_id,
                    &matched_delivery_number,
                ],
            )
            .await?;
            let mut updated_snapshot = old_snapshot.clone();
            updated_snapshot.ship_to = ship_to;
            updated_snapshot.reference = reference;
            updated_snapshot.notes = notes;
            updated_snapshot.matched_delivery_id = matched_delivery_id;
            updated_snapshot.matched_delivery_number = matched_delivery_number;
            updated_snapshot.revision += 1;
            let mut changes = vec![change(
                "packing_list",
                id,
                header_json(&old_snapshot),
                header_json(&updated_snapshot),
            )];

            if let Some(pkgs) = new_packages {
                for (alloc_id, qty) in &released_by_alloc {
                    sql.execute(
                        "UPDATE supply_chain_warehouse_picking_allocations \
                         SET packed_quantity = packed_quantity - $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, alloc_id, qty],
                    )
                    .await?;
                }
                for old_pkg in &old_snapshot.packages {
                    changes.push(change(
                        "packing_package",
                        old_pkg.id,
                        json!({"packing_list_id": id, "package_number": old_pkg.package_number, "package_type": old_pkg.package_type}),
                        json!({}),
                    ));
                }
                sql.execute(
                    "DELETE FROM supply_chain_warehouse_packing_package_lines \
                     WHERE tenant_id=$1 AND company_id=$2 AND packing_list_id=$3",
                    &[&tenant, &company, &id],
                )
                .await?;
                sql.execute(
                    "DELETE FROM supply_chain_warehouse_packing_packages \
                     WHERE tenant_id=$1 AND company_id=$2 AND packing_list_id=$3",
                    &[&tenant, &company, &id],
                )
                .await?;
                insert_packages(sql, tenant, company, id, &pkgs, &mut changes).await?;
                for (alloc_id, qty) in &new_reserve_by_alloc {
                    sql.execute(
                        "UPDATE supply_chain_warehouse_picking_allocations \
                         SET packed_quantity = packed_quantity + $4 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, alloc_id, qty],
                    )
                    .await?;
                }
            }
            Ok(((), changes))
        })
    })
    .await?;

    let saved = packing_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn complete(
    service: &Warehouse,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Outcome<PackingList>> {
    let current = refuse!(packing_records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::PackingListNotFound));
    if !current.status.can_complete() {
        return Ok(Outcome::Refused(Refusal::InvalidTransition {
            status: current.status.as_str(),
            target: "packed",
        }));
    }
    if current.packages.is_empty() || current.packages.iter().all(|p| p.lines.is_empty()) {
        return Ok(Outcome::Refused(Refusal::NoPackages));
    }
    if let Some(did) = current.matched_delivery_id {
        refuse!(
            resolve_matched_delivery(
                service,
                tx,
                scope,
                company,
                current.sales_order_id,
                Some(did),
                Some(id),
            )
            .await?
        );
    }
    let picking = picking_records::locked(tx, scope, company, current.picking_list_id)
        .await?
        .ok_or(Error::Internal)?;

    // If the picking list is already `picked` and every picked allocation is now packed
    // across non-cancelled packing lists, transition the picking list to `packed`.
    let all_allocs_packed = !picking.allocations.is_empty()
        && picking
            .allocations
            .iter()
            .all(|a| a.unpacked_quantity() <= Decimal::ZERO);
    let open_draft_packings: i64 = tx
        .sql()
        .query_one(
            "SELECT count(*) FROM supply_chain_warehouse_packing_lists \
             WHERE tenant_id=$1 AND company_id=$2 AND picking_list_id=$3 \
               AND status='draft' AND id <> $4",
            &[&scope.tenant(), &company, &picking.id, &id],
        )
        .await?
        .try_get(0)?;
    let mark_picking_packed =
        picking.status == PickingStatus::Picked && all_allocs_packed && open_draft_packings == 0;

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    let old_picking = picking.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let imp = scope_copy.impersonator().map(|i| i.user());
            let tenant = scope_copy.tenant();
            sql.execute(
                "UPDATE supply_chain_warehouse_packing_lists \
                 SET status='packed', packed_by_user_id=$4, packed_by_impersonator_id=$5, \
                     packed_at=clock_timestamp(), rule_revision = rule_revision + 1, updated_at=now() \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &id, &scope_copy.user(), &imp],
            )
            .await?;
            let mut updated_snapshot = old_snapshot.clone();
            updated_snapshot.status = PackingStatus::Packed;
            updated_snapshot.revision += 1;
            let mut changes = vec![change(
                "packing_list",
                id,
                header_json(&old_snapshot),
                header_json(&updated_snapshot),
            )];
            changes.push(
                packing_records::insert_event(
                    sql,
                    &scope_copy,
                    company,
                    id,
                    Some(PackingStatus::Draft),
                    PackingStatus::Packed,
                    None,
                )
                .await?,
            );
            if mark_picking_packed {
                sql.execute(
                    "UPDATE supply_chain_warehouse_picking_lists \
                     SET status='packed', packed_at=clock_timestamp(), \
                         rule_revision = rule_revision + 1, updated_at=now() \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company, &old_picking.id],
                )
                .await?;
                let mut new_picking = old_picking.clone();
                new_picking.status = PickingStatus::Packed;
                new_picking.revision += 1;
                changes.push(change(
                    "picking_list",
                    old_picking.id,
                    picking_records::header_json(&old_picking),
                    picking_records::header_json(&new_picking),
                ));
                let note = format!("Packed on PKG-{}", old_snapshot.packing_number);
                changes.push(
                    picking_records::insert_event(
                        sql,
                        &scope_copy,
                        company,
                        old_picking.id,
                        Some(old_picking.status),
                        PickingStatus::Packed,
                        Some(&note),
                    )
                    .await?,
                );
            }
            Ok(((), changes))
        })
    })
    .await?;

    let saved = packing_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    events::publish_packing_completed(service, tx, &saved).await?;
    Ok(Outcome::Saved(saved))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    reason: &str,
) -> Result<Outcome<PackingList>> {
    let current = refuse!(packing_records::locked(tx, scope, company, id)
        .await?
        .ok_or(Refusal::PackingListNotFound));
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
                crate::FieldError::new("reason", "is required"),
            ])))
        }
        Err(error) => return Ok(Outcome::Refused(Refusal::Invalid(vec![error]))),
    };
    let mut release_by_alloc: BTreeMap<i64, Decimal> = BTreeMap::new();
    for pkg in &current.packages {
        for line in &pkg.lines {
            *release_by_alloc
                .entry(line.picking_allocation_id)
                .or_default() += line.quantity;
        }
    }

    let scope_copy = scope.clone();
    let old_snapshot = current.clone();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let imp = scope_copy.impersonator().map(|i| i.user());
            let tenant = scope_copy.tenant();
            for (alloc_id, qty) in &release_by_alloc {
                sql.execute(
                    "UPDATE supply_chain_warehouse_picking_allocations \
                     SET packed_quantity = packed_quantity - $4 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company, alloc_id, qty],
                )
                .await?;
            }
            sql.execute(
                "UPDATE supply_chain_warehouse_packing_lists \
                 SET status='cancelled', cancel_reason=$4, \
                     cancelled_by_user_id=$5, cancelled_by_impersonator_id=$6, \
                     cancelled_at=clock_timestamp(), rule_revision = rule_revision + 1, updated_at=now() \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &id, &reason, &scope_copy.user(), &imp],
            )
            .await?;
            let mut updated_snapshot = old_snapshot.clone();
            updated_snapshot.status = PackingStatus::Cancelled;
            updated_snapshot.cancel_reason = Some(reason.clone());
            updated_snapshot.revision += 1;
            let mut changes = vec![change(
                "packing_list",
                id,
                header_json(&old_snapshot),
                header_json(&updated_snapshot),
            )];
            changes.push(
                packing_records::insert_event(
                    sql,
                    &scope_copy,
                    company,
                    id,
                    Some(PackingStatus::Draft),
                    PackingStatus::Cancelled,
                    Some(&reason),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;

    let saved = packing_records::get(tx.sql(), tx.context().tenant, company, id, true)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Outcome::Saved(saved))
}

async fn insert_packages(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company: i64,
    packing_list_id: i64,
    packages: &[ValidPackage],
    changes: &mut Vec<bilibi_database::Change>,
) -> Result<()> {
    for pkg in packages {
        let prow = sql
            .query_one(
                "INSERT INTO supply_chain_warehouse_packing_packages \
                 (tenant_id,company_id,packing_list_id,package_number,package_type,\
                  gross_weight,net_weight,weight_unit,length,width,height,dimension_unit,notes) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING id",
                &[
                    &tenant,
                    &company,
                    &packing_list_id,
                    &pkg.package_number,
                    &pkg.package_type,
                    &pkg.gross_weight,
                    &pkg.net_weight,
                    &pkg.weight_unit,
                    &pkg.length,
                    &pkg.width,
                    &pkg.height,
                    &pkg.dimension_unit,
                    &pkg.notes,
                ],
            )
            .await?;
        let pkg_id: i64 = prow.try_get(0)?;
        changes.push(change(
            "packing_package",
            pkg_id,
            json!({}),
            json!({
                "packing_list_id": packing_list_id,
                "package_number": pkg.package_number,
                "package_type": pkg.package_type,
                "gross_weight": pkg.gross_weight.map(|d| d.to_string()),
                "net_weight": pkg.net_weight.map(|d| d.to_string()),
                "weight_unit": pkg.weight_unit,
            }),
        ));
        for line in &pkg.lines {
            let lrow = sql
                .query_one(
                    "INSERT INTO supply_chain_warehouse_packing_package_lines \
                     (tenant_id,company_id,packing_list_id,package_id,picking_list_line_id,\
                      picking_allocation_id,line_number,item_ref,description,unit,lot_code,quantity) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id",
                    &[
                        &tenant,
                        &company,
                        &packing_list_id,
                        &pkg_id,
                        &line.picking_list_line_id,
                        &line.picking_allocation_id,
                        &line.line_number,
                        &line.item_ref,
                        &line.description,
                        &line.unit,
                        &line.lot_code,
                        &line.quantity,
                    ],
                )
                .await?;
            let lid: i64 = lrow.try_get(0)?;
            changes.push(change(
                "packing_package_line",
                lid,
                json!({}),
                json!({
                    "packing_list_id": packing_list_id,
                    "package_id": pkg_id,
                    "picking_allocation_id": line.picking_allocation_id,
                    "item_ref": line.item_ref,
                    "lot_code": line.lot_code,
                    "quantity": line.quantity.to_string(),
                }),
            ));
        }
    }
    Ok(())
}
