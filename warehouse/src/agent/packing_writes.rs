//! Write operations (preview + commit) for packing lists.
use super::picking_reads::{packing_detail_json, packing_summary_json, port_client};
use super::service;
use super::support::{agent_handler, company_write, db, expected_revision, id, review};
use crate::delivery_drafts::{claimed_delivery_ids, DeliveryDraftLookup};
use crate::{
    packing_ops, packing_records, picking_records, NewPackingList, NewPackingPackage,
    NewPackingPackageLine, PackingList, PackingListChanges, Refusal, PACK, PICKING_MANAGE,
};
use bilibi_agent_api::{json::Output, Error as AgentError, OperationClient, Result};
use bilibi_database::{Error as DbError, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const PACKING_CREATE: &str = "supply_chain.warehouse.packing_list.create";
pub(crate) const PACKING_UPDATE: &str = "supply_chain.warehouse.packing_list.update";
pub(crate) const PACKING_COMPLETE: &str = "supply_chain.warehouse.packing_list.complete";
pub(crate) const PACKING_CANCEL: &str = "supply_chain.warehouse.packing_list.cancel";

fn optional_text(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .map(|_| bilibi_agent_api::text_field(input, key))
}

fn parse_packages(input: &Value) -> Vec<NewPackingPackage> {
    input
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|pkg| NewPackingPackage {
            package_type: bilibi_agent_api::text_field(pkg, "package_type"),
            gross_weight: bilibi_agent_api::text_field(pkg, "gross_weight"),
            net_weight: bilibi_agent_api::text_field(pkg, "net_weight"),
            weight_unit: bilibi_agent_api::text_field(pkg, "weight_unit"),
            length: bilibi_agent_api::text_field(pkg, "length"),
            width: bilibi_agent_api::text_field(pkg, "width"),
            height: bilibi_agent_api::text_field(pkg, "height"),
            dimension_unit: bilibi_agent_api::text_field(pkg, "dimension_unit"),
            notes: bilibi_agent_api::text_field(pkg, "notes"),
            lines: pkg
                .get("lines")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|line| NewPackingPackageLine {
                    picking_allocation_id: line["picking_allocation_id"].as_i64().unwrap_or(0),
                    quantity: bilibi_agent_api::text_field(line, "quantity"),
                })
                .collect(),
        })
        .collect()
}

fn optional_positive_i64(input: &Value, key: &str) -> Option<Option<i64>> {
    let val = input.get(key)?;
    if val.is_null() {
        Some(None)
    } else if let Some(raw) = val.as_str() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Some(None)
        } else {
            Some(trimmed.parse::<i64>().ok())
        }
    } else {
        Some(val.as_i64())
    }
}

fn new_packing_list(input: &Value) -> NewPackingList {
    NewPackingList {
        picking_list_id: input["picking_list_id"].as_i64().unwrap_or(0),
        ship_to: bilibi_agent_api::text_field(input, "ship_to"),
        reference: bilibi_agent_api::text_field(input, "reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        matched_delivery_id: optional_positive_i64(input, "matched_delivery_id").flatten(),
        packages: parse_packages(input),
    }
}

fn packing_changes(input: &Value) -> PackingListChanges {
    PackingListChanges {
        ship_to: optional_text(input, "ship_to"),
        reference: optional_text(input, "reference"),
        notes: optional_text(input, "notes"),
        matched_delivery_id: optional_positive_i64(input, "matched_delivery_id"),
        packages: input.get("packages").map(|_| parse_packages(input)),
    }
}

async fn load_packing(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    packing_id: i64,
) -> Result<PackingList> {
    let found = if let Some(tx) = client.transaction() {
        packing_records::get(tx, scope.tenant(), company, packing_id, true)
            .await
            .map_err(db)?
    } else {
        let conn = client.sql_client().await.map_err(db)?;
        packing_records::get(conn, scope.tenant(), company, packing_id, true)
            .await
            .map_err(db)?
    };
    found.ok_or(AgentError::NotFound)
}

async fn commit_check_revision(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    id: i64,
    expected: i32,
) -> bilibi_database::Result<()> {
    let row = tx
        .sql()
        .query_opt(
            "SELECT rule_revision FROM supply_chain_warehouse_packing_lists \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE",
            &[&scope.tenant(), &company_id, &id],
        )
        .await?
        .ok_or(DbError::NotFound)?;
    let actual: i32 = row.get(0);
    if actual != expected {
        return Err(DbError::Conflict);
    }
    Ok(())
}

async fn preview_matched_delivery(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    sales_order_id: Option<i64>,
    matched_delivery_id: Option<i64>,
    exclude_packing_id: Option<i64>,
) -> Result<()> {
    let Some(did) = matched_delivery_id else {
        return Ok(());
    };
    if did <= 0 {
        return Err(bilibi_agent_api::invalid(
            "matched_delivery_id",
            "must be a positive integer",
        ));
    }
    let Some(so_id) = sales_order_id else {
        return Err(super::support::refusal(scope, Refusal::DeliveryDraftNotFound));
    };
    let pc = port_client(client).await?;
    let claimed = claimed_delivery_ids(pc, scope.tenant(), company_id, exclude_packing_id)
        .await
        .map_err(db)?;
    if claimed.contains(&did) {
        return Err(super::support::refusal(
            scope,
            Refusal::DeliveryDraftAlreadyMatched {
                delivery_number: format!("#{did}"),
            },
        ));
    }
    match service()?
        .delivery_drafts_for(pc, scope, company_id, so_id, exclude_packing_id)
        .await
        .map_err(db)?
    {
        DeliveryDraftLookup::Unavailable => Err(super::support::refusal(
            scope,
            Refusal::DeliveryDraftUnavailable,
        )),
        DeliveryDraftLookup::Available(drafts) => {
            if drafts.iter().any(|d| d.id == did) {
                Ok(())
            } else {
                Err(super::support::refusal(scope, Refusal::DeliveryDraftNotFound))
            }
        }
    }
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        PICKING_MANAGE,
        "Create a packing list",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let data = new_packing_list(input);
    if let Some(did) = data.matched_delivery_id {
        let picking = if let Some(tx) = client.transaction() {
            picking_records::get(tx, scope.tenant(), company_id, data.picking_list_id, false)
                .await
                .map_err(db)?
        } else {
            let conn = client.sql_client().await.map_err(db)?;
            picking_records::get(conn, scope.tenant(), company_id, data.picking_list_id, false)
                .await
                .map_err(db)?
        }
        .ok_or_else(|| super::support::refusal(scope, Refusal::PickingListNotFound))?;
        preview_matched_delivery(
            client,
            scope,
            company_id,
            picking.sales_order_id,
            Some(did),
            None,
        )
        .await?;
        reviewed["matched_delivery_id"] = json!(did);
    }
    reviewed["picking_list_id"] = json!(data.picking_list_id);
    reviewed["package_count"] = json!(data.packages.len());
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let data = new_packing_list(input);
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        PICKING_MANAGE,
        packing_ops::create(warehouse, tx, scope, company_id, &data),
        |saved| packing_detail_json(&saved)
    )
}

async fn preview_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        PICKING_MANAGE,
        "Update draft packing list",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let packing_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let changes = packing_changes(input);
    let current = load_packing(client, scope, company_id, packing_id).await?;
    if current.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    if let Some(requested) = changes.matched_delivery_id {
        preview_matched_delivery(
            client,
            scope,
            company_id,
            current.sales_order_id,
            requested,
            Some(packing_id),
        )
        .await?;
        reviewed["matched_delivery_id"] = json!(requested);
    }
    reviewed["record"] = packing_summary_json(&current);
    Ok(reviewed)
}

async fn commit_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let packing_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let changes = packing_changes(input);
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        PICKING_MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, packing_id, expected).await?;
            packing_ops::update(warehouse, tx, scope, company_id, packing_id, &changes).await
        },
        |saved| packing_detail_json(&saved)
    )
}

async fn preview_complete(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, PACK, "Complete packing list").await?;
    let company_id = id(input, "company_id")?;
    let packing_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let current = load_packing(client, scope, company_id, packing_id).await?;
    if current.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    if let Some(did) = current.matched_delivery_id {
        preview_matched_delivery(
            client,
            scope,
            company_id,
            current.sales_order_id,
            Some(did),
            Some(packing_id),
        )
        .await?;
    }
    reviewed["record"] = packing_summary_json(&current);
    Ok(reviewed)
}

async fn commit_complete(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let packing_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        PACK,
        async {
            commit_check_revision(tx, scope, company_id, packing_id, expected).await?;
            packing_ops::complete(warehouse, tx, scope, company_id, packing_id).await
        },
        |saved| packing_detail_json(&saved)
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        PICKING_MANAGE,
        "Cancel draft packing list",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let packing_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let current = load_packing(client, scope, company_id, packing_id).await?;
    if current.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    let reason = bilibi_agent_api::text_field(input, "reason");
    crate::validate::text("reason", &reason, 500, true)
        .map_err(|e| bilibi_agent_api::invalid(e.field, e.message))?;
    reviewed["record"] = packing_summary_json(&current);
    reviewed["reason"] = json!(reason);
    Ok(reviewed)
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let packing_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        PICKING_MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, packing_id, expected).await?;
            packing_ops::cancel(tx, scope, company_id, packing_id, &reason).await
        },
        |saved| packing_detail_json(&saved)
    )
}

agent_handler!(CreatePackingList, preview_create, commit_create);
agent_handler!(UpdatePackingList, preview_update, commit_update);
agent_handler!(CompletePackingList, preview_complete, commit_complete);
agent_handler!(CancelPackingList, preview_cancel, commit_cancel);

pub(crate) static CREATE_PACKING_HANDLER: CreatePackingList = CreatePackingList;
pub(crate) static UPDATE_PACKING_HANDLER: UpdatePackingList = UpdatePackingList;
pub(crate) static COMPLETE_PACKING_HANDLER: CompletePackingList = CompletePackingList;
pub(crate) static CANCEL_PACKING_HANDLER: CancelPackingList = CancelPackingList;

pub(super) fn create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "picking_list_id", "packages"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "picking_list_id": {"type": "integer", "minimum": 1},
            "ship_to": {"type": "string", "maxLength": 500},
            "reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "matched_delivery_id": {"type": "integer", "nullable": true, "minimum": 1},
            "packages": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["package_type", "lines"],
                    "properties": {
                        "package_type": {"type": "string", "maxLength": 64},
                        "gross_weight": {"type": "string"},
                        "net_weight": {"type": "string"},
                        "weight_unit": {"type": "string", "maxLength": 16},
                        "length": {"type": "string"},
                        "width": {"type": "string"},
                        "height": {"type": "string"},
                        "dimension_unit": {"type": "string", "maxLength": 16},
                        "notes": {"type": "string", "maxLength": 500},
                        "lines": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["picking_allocation_id", "quantity"],
                                "properties": {
                                    "picking_allocation_id": {"type": "integer", "minimum": 1},
                                    "quantity": {"type": "string"}
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

pub(super) fn update_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id", "expected_revision"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "ship_to": {"type": "string", "maxLength": 500},
            "reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "matched_delivery_id": {"type": "integer", "nullable": true, "minimum": 1},
            "packages": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["package_type", "lines"],
                    "properties": {
                        "package_type": {"type": "string", "maxLength": 64},
                        "gross_weight": {"type": "string"},
                        "net_weight": {"type": "string"},
                        "weight_unit": {"type": "string", "maxLength": 16},
                        "length": {"type": "string"},
                        "width": {"type": "string"},
                        "height": {"type": "string"},
                        "dimension_unit": {"type": "string", "maxLength": 16},
                        "notes": {"type": "string", "maxLength": 500},
                        "lines": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["picking_allocation_id", "quantity"],
                                "properties": {
                                    "picking_allocation_id": {"type": "integer", "minimum": 1},
                                    "quantity": {"type": "string"}
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

pub(super) fn complete_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id", "expected_revision"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1}
        }
    })
}

pub(super) fn cancel_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id", "expected_revision", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}
