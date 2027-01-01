//! "Choose picking location" modal used when creating a picking list from a
//! confirmed sales order before a default picking location is set.
use super::picking_choices::{code_control, decode_custom_code, location_choice, CodeControlSpec};
use super::{calls, or_empty, picking_address, Core};
use crate::order_lookup::OpenOrder;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, Choice, Field, Html, InputKind};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct LocationOption {
    pub code: String,
    pub label: String,
}

pub(super) struct PendingSalesOrderPick {
    pub company_id: i64,
    pub sales_order_id: i64,
    pub sales_order_number: String,
    pub location_code: String,
    pub save_as_default: bool,
    pub suggestions: Vec<LocationOption>,
}

pub(super) struct SalesOrderPickModal {
    pub open: bool,
    pub description: String,
    pub location: Html,
    pub can_configure: bool,
    pub save_as_default: Field,
    pub settings_href: String,
}

pub(super) enum SalesOrderPickOutcome {
    Opened(PendingSalesOrderPick),
    Created(String, String),
    Error(String),
}

impl SalesOrderPickModal {
    pub(super) fn closed() -> Self {
        Self {
            open: false,
            description: String::new(),
            location: Html::EMPTY,
            can_configure: false,
            save_as_default: Field::in_form("pick_so", "save_as_default"),
            settings_href: String::new(),
        }
    }
}

impl PendingSalesOrderPick {
    pub(super) fn read_form(&mut self, payload: &Value) -> Result<()> {
        let values = params::form_values_checked(payload, "pick_so", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        if let Some(code) = values.get("warehouse_location_code") {
            self.location_code = decode_custom_code(code);
        }
        if let Some(flag) = values.get("save_as_default") {
            self.save_as_default = flag == "true";
        }
        Ok(())
    }

    pub(super) fn build_view(&self, can_configure: bool) -> Result<SalesOrderPickModal> {
        let options: Vec<Choice> = self
            .suggestions
            .iter()
            .map(|opt| location_choice(&opt.code, &opt.label))
            .collect();
        let location = code_control(CodeControlSpec {
            id: "picking-so-location",
            form: "pick_so",
            name: "warehouse_location_code",
            label: "Warehouse location",
            value: &self.location_code,
            placeholder: "MAIN-WH",
            required: true,
            allow_custom: true,
            custom_label: "Use location",
            autofocus: true,
            options: &options,
            ..Default::default()
        })?;
        let save_as_default = Field::in_form("pick_so", "save_as_default")
            .id("picking-so-save-default")
            .label("Save as default picking location for this company")
            .kind(InputKind::Checkbox)
            .checked(self.save_as_default);
        Ok(SalesOrderPickModal {
            open: true,
            description: format!(
                "Pick {} from a warehouse location.",
                self.sales_order_number
            ),
            location,
            can_configure,
            save_as_default,
            settings_href: format!("/system/settings?company={}", self.company_id),
        })
    }
}

pub(super) async fn start_from_sales_order(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    key: &str,
    sales_orders: &[OpenOrder],
) -> Result<SalesOrderPickOutcome> {
    let Some(order) = sales_orders
        .iter()
        .find(|order| key == format!("{}:{}", order.company_id, order.sales_order_id))
    else {
        return Ok(SalesOrderPickOutcome::Error(
            "Choose an open confirmed sales order.".into(),
        ));
    };
    let (cid, so_id) = (order.company_id, order.sales_order_id);
    let loc = core
        .warehouse
        .get_default_picking_location(db, scope, cid)
        .await?
        .unwrap_or_default();
    if loc.is_empty() {
        let sales_order_number = order.sales_order_number.clone();
        let known = or_empty(core.warehouse.list_location_codes(db, scope, cid).await)?;
        let factory_locations = core.resolve_locations(db, scope, &[cid]).await;
        let mut by_code: BTreeMap<String, String> = BTreeMap::new();
        for (code, name) in factory_locations.for_company(cid) {
            by_code.insert(code, name);
        }
        for code in known {
            by_code.entry(code).or_default();
        }
        let suggestions = by_code
            .into_iter()
            .map(|(code, label)| LocationOption { code, label })
            .collect();
        return Ok(SalesOrderPickOutcome::Opened(PendingSalesOrderPick {
            company_id: cid,
            sales_order_id: so_id,
            sales_order_number,
            location_code: String::new(),
            save_as_default: false,
            suggestions,
        }));
    }
    submit_sales_order_pick(
        db,
        core,
        scope,
        credential,
        "create_from_sales_order",
        cid,
        so_id,
        &loc,
        false,
    )
    .await
}

pub(super) async fn confirm_from_sales_order(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    pending: &mut PendingSalesOrderPick,
    can_configure: bool,
    payload: &Value,
) -> Result<SalesOrderPickOutcome> {
    pending.read_form(payload)?;
    submit_sales_order_pick(
        db,
        core,
        scope,
        credential,
        "confirm_create_from_sales_order",
        pending.company_id,
        pending.sales_order_id,
        &pending.location_code,
        pending.save_as_default && can_configure,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn submit_sales_order_pick(
    db: &mut Db,
    core: &Core,
    scope: &Scope,
    credential: &str,
    event: &str,
    company_id: i64,
    sales_order_id: i64,
    location_code: &str,
    save_as_default: bool,
) -> Result<SalesOrderPickOutcome> {
    let input = json!({
        "company_id": company_id,
        "warehouse_location_code": location_code,
        "sales_order_id": sales_order_id,
        "lines": [],
    });
    match calls::submit(
        db,
        core,
        scope,
        credential,
        event,
        crate::agent::PICKING_CREATE,
        input,
    )
    .await?
    {
        Ok(wrote) => {
            let id = wrote.number("id")?;
            let saved_default = if save_as_default {
                calls::submit(
                    db,
                    core,
                    scope,
                    credential,
                    event,
                    crate::agent::CONFIGURE_PICKING_LOC,
                    json!({
                        "company_id": company_id,
                        "default_picking_location_code": location_code,
                    }),
                )
                .await?
                .is_ok()
            } else {
                false
            };
            let message = if saved_default {
                "Picking list created and default picking location saved."
            } else {
                "Picking list created from sales order."
            };
            Ok(SalesOrderPickOutcome::Created(
                picking_address(id),
                message.into(),
            ))
        }
        Err(msg) => Ok(SalesOrderPickOutcome::Error(msg)),
    }
}
