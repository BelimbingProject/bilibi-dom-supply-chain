//! Optional `bilibi_agent_api::Registry` reads for Factory Inventory and Core
//! Product catalogs used to populate Warehouse picker choices.
use super::picking_choices::ItemChoiceInfo;
use super::Core;
use bilibi_database::Db;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(super) struct IdentityRow {
    pub item_id: i64,
    pub code: String,
    pub sku: String,
    pub on_hand: String,
    pub unit_code: String,
    pub location: String,
}

pub(super) async fn read_factory_units(
    core: &Core,
    db: &mut Db,
    scope: &Scope,
    company_id: i64,
) -> Vec<(String, String)> {
    let Ok(value) = core
        .registry
        .read(
            db,
            scope,
            "factory.inventory.unit.list",
            &json!({"company_id": company_id}),
        )
        .await
    else {
        return Vec::new();
    };
    let Some(rows) = value.get("result").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| !row.get("retired").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|row| {
            let code = row.get("code")?.as_str()?.trim();
            if code.is_empty() {
                return None;
            }
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            Some((code.to_owned(), name.to_owned()))
        })
        .collect()
}

pub(super) async fn read_factory_materials(
    core: &Core,
    db: &mut Db,
    scope: &Scope,
    company_id: i64,
) -> Vec<ItemChoiceInfo> {
    let Ok(value) = core
        .registry
        .read(
            db,
            scope,
            "factory.inventory.material.list",
            &json!({"company_id": company_id, "limit": 500}),
        )
        .await
    else {
        return Vec::new();
    };
    let Some(rows) = value.get("result").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| !row.get("retired").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|row| {
            let code = row.get("sku")?.as_str()?.trim();
            if code.is_empty() {
                return None;
            }
            let name = row
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let unit = row
                .get("native_unit_code")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            Some(ItemChoiceInfo {
                code: code.to_owned(),
                name: name.to_owned(),
                unit: unit.to_owned(),
            })
        })
        .collect()
}

pub(super) async fn read_core_products(
    core: &Core,
    db: &mut Db,
    scope: &Scope,
) -> Vec<ItemChoiceInfo> {
    let Ok(value) = core
        .registry
        .read(
            db,
            scope,
            "core.product.list",
            &json!({"status": "active", "page_size": 100}),
        )
        .await
    else {
        return Vec::new();
    };
    let Some(rows) = value
        .get("result")
        .and_then(|r| r.get("products"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let code = row.get("code")?.as_str()?.trim();
            if code.is_empty() {
                return None;
            }
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let unit = row
                .get("base_unit")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            Some(ItemChoiceInfo {
                code: code.to_owned(),
                name: name.to_owned(),
                unit: unit.to_owned(),
            })
        })
        .collect()
}

pub(super) async fn read_factory_identities(
    core: &Core,
    db: &mut Db,
    scope: &Scope,
    company_id: i64,
) -> Vec<IdentityRow> {
    let Ok(value) = core
        .registry
        .read(
            db,
            scope,
            "factory.inventory.identity.list",
            &json!({"company_id": company_id, "status": "available", "limit": 500}),
        )
        .await
    else {
        return Vec::new();
    };
    let Some(rows) = value.get("result").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let code = row.get("code")?.as_str()?.trim();
            if code.is_empty() {
                return None;
            }
            let item_id = row.get("item_id").and_then(Value::as_i64).unwrap_or(0);
            let sku = row
                .get("sku")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let on_hand = row
                .get("on_hand")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let unit_code = row
                .get("unit_code")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let location = row
                .get("location")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            Some(IdentityRow {
                item_id,
                code: code.to_owned(),
                sku: sku.to_owned(),
                on_hand: on_hand.to_owned(),
                unit_code: unit_code.to_owned(),
                location: location.to_owned(),
            })
        })
        .collect()
}
