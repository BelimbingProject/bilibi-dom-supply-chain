//! Write operations (preview + commit) for picking lists and default picking location.
use super::picking_reads::{picking_detail_json, picking_summary_json, port_client};
use super::service;
use super::support::{agent_handler, company_write, db, expected_revision, id, review};
use crate::{
    picking_ops, picking_records, ConfirmPickInput, NewPickAllocation, NewPickingList,
    NewPickingListLine, PickingList, PickingListChanges, ShortPickInput, CONFIGURE, PICK,
    PICKING_MANAGE,
};
use bilibi_agent_api::{json::Output, Error as AgentError, OperationClient, Result};
use bilibi_database::{Error as DbError, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const CONFIGURE_PICKING_LOC: &str = "supply_chain.warehouse.picking_location.configure";
pub(crate) const PICKING_CREATE: &str = "supply_chain.warehouse.picking_list.create";
pub(crate) const PICKING_UPDATE: &str = "supply_chain.warehouse.picking_list.update";
pub(crate) const PICKING_CONFIRM: &str = "supply_chain.warehouse.picking_list.pick";
pub(crate) const PICKING_CANCEL: &str = "supply_chain.warehouse.picking_list.cancel";

fn optional_text(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .map(|_| bilibi_agent_api::text_field(input, key))
}

fn optional_positive_i32(line: &Value, index: usize, key: &str) -> Result<Option<i32>> {
    let Some(value) = line.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let parsed = value
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v >= 1)
        .ok_or_else(|| {
            AgentError::InvalidInput(std::collections::BTreeMap::from([(
                format!("lines.{index}.{key}"),
                vec!["must be a positive 32-bit integer".into()],
            )]))
        })?;
    Ok(Some(parsed))
}

fn parse_picking_lines(input: &Value) -> Result<Vec<NewPickingListLine>> {
    let Some(items) = input.get("lines").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut lines = Vec::with_capacity(items.len());
    for (idx, line) in items.iter().enumerate() {
        lines.push(NewPickingListLine {
            source_order_line_number: optional_positive_i32(line, idx, "source_order_line_number")?,
            product_id: line.get("product_id").and_then(Value::as_i64),
            item_ref: bilibi_agent_api::text_field(line, "item_ref"),
            description: bilibi_agent_api::text_field(line, "description"),
            unit: bilibi_agent_api::text_field(line, "unit"),
            bin_code: bilibi_agent_api::text_field(line, "bin_code"),
            pick_sequence: optional_positive_i32(line, idx, "pick_sequence")?,
            requested_quantity: bilibi_agent_api::text_field(line, "requested_quantity"),
        });
    }
    Ok(lines)
}

fn new_picking_list(input: &Value) -> Result<NewPickingList> {
    Ok(NewPickingList {
        warehouse_location_code: bilibi_agent_api::text_field(input, "warehouse_location_code"),
        sales_order_id: input.get("sales_order_id").and_then(Value::as_i64),
        sales_order_number: bilibi_agent_api::text_field(input, "sales_order_number"),
        customer_kind: bilibi_agent_api::text_field(input, "customer_kind"),
        customer_id: input.get("customer_id").and_then(Value::as_i64),
        customer_code: bilibi_agent_api::text_field(input, "customer_code"),
        reference: bilibi_agent_api::text_field(input, "reference"),
        notes: bilibi_agent_api::text_field(input, "notes"),
        lines: parse_picking_lines(input)?,
    })
}

fn picking_changes(input: &Value) -> Result<PickingListChanges> {
    Ok(PickingListChanges {
        warehouse_location_code: optional_text(input, "warehouse_location_code"),
        reference: optional_text(input, "reference"),
        notes: optional_text(input, "notes"),
        lines: input
            .get("lines")
            .map(|_| parse_picking_lines(input))
            .transpose()?,
    })
}

fn confirm_pick_input(input: &Value) -> ConfirmPickInput {
    let allocations = input
        .get("allocations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|row| NewPickAllocation {
            picking_list_line_id: row["picking_list_line_id"].as_i64().unwrap_or(0),
            lot_code: bilibi_agent_api::text_field(row, "lot_code"),
            quantity: bilibi_agent_api::text_field(row, "quantity"),
        })
        .collect();
    let short_picks = input
        .get("short_picks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|row| ShortPickInput {
            picking_list_line_id: row["picking_list_line_id"].as_i64().unwrap_or(0),
            short_quantity: bilibi_agent_api::text_field(row, "short_quantity"),
            reason: bilibi_agent_api::text_field(row, "reason"),
        })
        .collect();
    ConfirmPickInput {
        allocations,
        short_picks,
    }
}

async fn load_picking(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    picking_id: i64,
) -> Result<PickingList> {
    let found = if let Some(tx) = client.transaction() {
        picking_records::get(tx, scope.tenant(), company, picking_id, true)
            .await
            .map_err(db)?
    } else {
        let conn = client.sql_client().await.map_err(db)?;
        picking_records::get(conn, scope.tenant(), company, picking_id, true)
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
            "SELECT rule_revision FROM supply_chain_warehouse_picking_lists \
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

async fn preview_configure(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(
        client,
        scope,
        input,
        CONFIGURE,
        "Set default picking location",
    )
    .await?;
    let raw = optional_text(input, "default_picking_location_code");
    let next = match raw.as_deref() {
        None => None,
        Some(text) if text.trim().is_empty() => None,
        Some(text) => crate::validate::location_code("default_picking_location_code", text, true)
            .map_err(|e| bilibi_agent_api::invalid(e.field, e.message))?,
    };
    reviewed["default_picking_location_code"] = json!(next);
    Ok(reviewed)
}

async fn commit_configure(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let raw = optional_text(input, "default_picking_location_code");
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        CONFIGURE,
        picking_ops::configure_default_picking_location(
            warehouse,
            tx,
            scope,
            company_id,
            raw.as_deref(),
        ),
        |saved| json!({"company_id": company_id, "default_picking_location_code": saved})
    )
}

async fn preview_allocation(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    order_id: i64,
    prior: Option<&PickingList>,
    lines: Option<&[NewPickingListLine]>,
) -> Result<usize> {
    let order = service()?
        .sales_order(port_client(client).await?, scope, company, order_id)
        .await
        .map_err(db)?
        .ok_or_else(|| super::support::refusal(scope, crate::Refusal::SalesOrderNotFound))?;
    if let (Some(list), None) = (prior, lines) {
        crate::sales_balance::check_draft(list, &order)
            .map_err(|r| super::support::refusal(scope, r))?;
        return Ok(list.lines.len());
    }
    let lines = lines.unwrap_or_default();
    if lines.is_empty() && prior.is_none() {
        let open = order
            .lines
            .iter()
            .filter(|l| l.open_quantity() > rust_decimal::Decimal::ZERO)
            .count();
        if order.status != "confirmed" || open == 0 {
            return Err(super::support::refusal(
                scope,
                crate::Refusal::SalesOrderNotOpen,
            ));
        }
        return Ok(open);
    }
    let prior = prior.map(|list| list.lines.as_slice()).unwrap_or_default();
    let mut valid = crate::picking_validate::picking_lines(lines)
        .map_err(|r| super::support::refusal(scope, r))?;
    crate::picking_validate::allocate_sales_order(&order, prior, &mut valid)
        .map_err(|r| super::support::refusal(scope, r))?;
    Ok(valid.len())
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
        "Create a picking list",
    )
    .await?;
    let data = new_picking_list(input)?;
    let line_count = if let Some(order_id) = data.sales_order_id {
        preview_allocation(
            client,
            scope,
            id(input, "company_id")?,
            order_id,
            None,
            Some(&data.lines),
        )
        .await?
    } else {
        data.lines.len()
    };
    reviewed["warehouse_location_code"] = json!(data.warehouse_location_code.trim().to_uppercase());
    reviewed["sales_order_id"] = json!(data.sales_order_id);
    reviewed["line_count"] = json!(line_count);
    Ok(reviewed)
}

async fn commit_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let mut data = new_picking_list(input)?;
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        PICKING_MANAGE,
        async {
            if data.warehouse_location_code.trim().is_empty() {
                if let Some(def) = picking_ops::read_default_picking_location(
                    tx.sql(),
                    warehouse,
                    scope,
                    company_id,
                )
                .await?
                {
                    data.warehouse_location_code = def;
                }
            }
            picking_ops::create(warehouse, tx, scope, company_id, &data).await
        },
        |saved| picking_detail_json(&saved)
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
        "Update draft picking list",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let picking_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let changes = picking_changes(input)?;
    let current = load_picking(client, scope, company_id, picking_id).await?;
    if current.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    if let Some(order_id) = current.sales_order_id {
        preview_allocation(
            client,
            scope,
            company_id,
            order_id,
            Some(&current),
            changes.lines.as_deref(),
        )
        .await?;
    }
    reviewed["record"] = picking_summary_json(&current);
    Ok(reviewed)
}

async fn commit_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let picking_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let changes = picking_changes(input)?;
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        PICKING_MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, picking_id, expected).await?;
            picking_ops::update(warehouse, tx, scope, company_id, picking_id, &changes).await
        },
        |saved| picking_detail_json(&saved)
    )
}

async fn preview_pick(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    let mut reviewed = review(client, scope, input, PICK, "Confirm pick quantities").await?;
    let company_id = id(input, "company_id")?;
    let picking_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let mut current = load_picking(client, scope, company_id, picking_id).await?;
    if current.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    let pick = confirm_pick_input(input);
    service()?
        .limit_picks(
            port_client(client).await?,
            scope,
            std::slice::from_mut(&mut current),
        )
        .await
        .map_err(db)?;
    crate::picking_validate::confirm_pick(&current, &pick)
        .map_err(|r| super::support::refusal(scope, r))?;
    reviewed["record"] = picking_summary_json(&current);
    reviewed["allocations"] = json!(pick.allocations.len());
    reviewed["short_picks"] = json!(pick.short_picks.len());
    Ok(reviewed)
}

async fn commit_pick(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let picking_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let pick = confirm_pick_input(input);
    let warehouse = service()?;
    company_write!(
        tx,
        scope,
        company_id,
        PICK,
        async {
            commit_check_revision(tx, scope, company_id, picking_id, expected).await?;
            picking_ops::confirm_pick(warehouse, tx, scope, company_id, picking_id, &pick).await
        },
        |saved| picking_detail_json(&saved)
    )
}

async fn preview_cancel(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut reviewed = review(client, scope, input, PICKING_MANAGE, "Cancel picking list").await?;
    let company_id = id(input, "company_id")?;
    let picking_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let current = load_picking(client, scope, company_id, picking_id).await?;
    if current.revision != expected {
        return Err(AgentError::Backend(DbError::Conflict));
    }
    let reason = bilibi_agent_api::text_field(input, "reason");
    crate::validate::text("reason", &reason, 500, true)
        .map_err(|e| bilibi_agent_api::invalid(e.field, e.message))?;
    reviewed["record"] = picking_summary_json(&current);
    reviewed["reason"] = json!(reason);
    Ok(reviewed)
}

async fn commit_cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let picking_id = id(input, "id")?;
    let expected = expected_revision(input)?;
    let reason = bilibi_agent_api::text_field(input, "reason");
    company_write!(
        tx,
        scope,
        company_id,
        PICKING_MANAGE,
        async {
            commit_check_revision(tx, scope, company_id, picking_id, expected).await?;
            picking_ops::cancel(tx, scope, company_id, picking_id, &reason).await
        },
        |saved| picking_detail_json(&saved)
    )
}

agent_handler!(ConfigurePickingLoc, preview_configure, commit_configure);
agent_handler!(CreatePickingList, preview_create, commit_create);
agent_handler!(UpdatePickingList, preview_update, commit_update);
agent_handler!(ConfirmPickOp, preview_pick, commit_pick);
agent_handler!(CancelPickingList, preview_cancel, commit_cancel);

pub(crate) static CONFIGURE_PICKING_LOC_HANDLER: ConfigurePickingLoc = ConfigurePickingLoc;
pub(crate) static CREATE_PICKING_HANDLER: CreatePickingList = CreatePickingList;
pub(crate) static UPDATE_PICKING_HANDLER: UpdatePickingList = UpdatePickingList;
pub(crate) static CONFIRM_PICK_HANDLER: ConfirmPickOp = ConfirmPickOp;
pub(crate) static CANCEL_PICKING_HANDLER: CancelPickingList = CancelPickingList;

pub(super) fn configure_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "default_picking_location_code": {"type": "string", "maxLength": 64}
        }
    })
}

pub(super) fn create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "warehouse_location_code": {"type": "string", "maxLength": 64},
            "sales_order_id": {"type": "integer", "minimum": 1},
            "sales_order_number": {"type": "string", "maxLength": 64},
            "customer_kind": {"type": "string", "maxLength": 24},
            "customer_id": {"type": "integer", "minimum": 1},
            "customer_code": {"type": "string", "maxLength": 64},
            "reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["item_ref", "unit", "requested_quantity"],
                    "properties": {
                        "source_order_line_number": {"type": "integer", "minimum": 1},
                        "product_id": {"type": "integer", "minimum": 1},
                        "item_ref": {"type": "string", "maxLength": 100},
                        "description": {"type": "string", "maxLength": 500},
                        "unit": {"type": "string", "maxLength": 32},
                        "bin_code": {"type": "string", "maxLength": 64},
                        "pick_sequence": {"type": "integer", "minimum": 1},
                        "requested_quantity": {"type": "string"}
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
            "warehouse_location_code": {"type": "string", "maxLength": 64},
            "reference": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "maxLength": 1000},
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["item_ref", "unit", "requested_quantity"],
                    "properties": {
                        "source_order_line_number": {"type": "integer", "minimum": 1},
                        "product_id": {"type": "integer", "minimum": 1},
                        "item_ref": {"type": "string", "maxLength": 100},
                        "description": {"type": "string", "maxLength": 500},
                        "unit": {"type": "string", "maxLength": 32},
                        "bin_code": {"type": "string", "maxLength": 64},
                        "pick_sequence": {"type": "integer", "minimum": 1},
                        "requested_quantity": {"type": "string"}
                    }
                }
            }
        }
    })
}

pub(super) fn confirm_pick_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id", "expected_revision"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "allocations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["picking_list_line_id", "quantity"],
                    "properties": {
                        "picking_list_line_id": {"type": "integer", "minimum": 1},
                        "lot_code": {"type": "string", "maxLength": 255},
                        "quantity": {"type": "string"}
                    }
                }
            },
            "short_picks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["picking_list_line_id", "short_quantity", "reason"],
                    "properties": {
                        "picking_list_line_id": {"type": "integer", "minimum": 1},
                        "short_quantity": {"type": "string"},
                        "reason": {"type": "string", "maxLength": 500}
                    }
                }
            }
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
