//! Reviewed operations for price agreements, price lookup, purchase returns
//! and saving a request or order. Each commit calls the same facade functions
//! the pages use, on the plan's transaction.
use crate::agent_operations::{archived, events, integer, refusal};
use crate::{
    order_lifecycle, prices, requests, returns, NewGoodsReturn, NewOrder, NewOrderLine,
    NewPriceAgreement, NewRequest, NewRequestLine, OrderChanges, Outcome, PriceAgreementChanges,
    RequestChanges, ReturnLineInput, APPROVE_ORDERS, CONFIGURE, MANAGE_ORDERS, MANAGE_REQUESTS,
    MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Guide, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) const PRICE_SAVE: &str = "supply_chain.purchasing.price_agreement.save";
pub(crate) const PRICE_LOOKUP: &str = "supply_chain.purchasing.price.lookup";
pub(crate) const RETURN_SAVE: &str = "supply_chain.purchasing.return.save";
pub(crate) const RETURN_SUBMIT: &str = "supply_chain.purchasing.return.submit";
pub(crate) const RETURN_POST: &str = "supply_chain.purchasing.return.post";
pub(crate) const RETURN_CANCEL: &str = "supply_chain.purchasing.return.cancel";
pub(crate) const REQUEST_SAVE: &str = "supply_chain.purchasing.request.save";
pub(crate) const ORDER_SAVE: &str = "supply_chain.purchasing.order.save";

fn custom_fields(input: &Value) -> bilibi_agent_api::Result<Map<String, Value>> {
    match &input["custom_fields"] {
        Value::Null => Ok(Map::new()),
        Value::Object(fields) => Ok(fields.clone()),
        _ => Err(Error::InvalidInput(BTreeMap::from([(
            "custom_fields".into(),
            vec!["must be an object".into()],
        )]))),
    }
}

fn text_opt(input: &Value, field: &str) -> Option<String> {
    input.get(field).and_then(Value::as_str).map(str::to_owned)
}

async fn lock_company(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> bilibi_agent_api::Result<()> {
    crate::authorize(tx.sql(), scope, company_id, capability).await?;
    match bilibi_company::require_writable(tx.sql(), scope, company_id, true).await {
        Ok(_) => Ok(()),
        Err(bilibi_company::WriteError::Archived) => Err(archived()),
        Err(bilibi_company::WriteError::NotFound) => Err(Error::NotFound),
        Err(_) => Err(bilibi_database::Error::Internal.into()),
    }
}

async fn preview_lock(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> bilibi_agent_api::Result<()> {
    bilibi_company::authorize_work_target(client, scope, company_id, capability).await?;
    let company = client
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE",
            &[&scope.tenant(), &company_id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    if company.get::<_, String>(0) == "archived" {
        return Err(archived());
    }
    Ok(())
}

fn order_lines(input: &Value) -> Vec<NewOrderLine> {
    input["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| NewOrderLine {
            description: bilibi_agent_api::text_field(line, "description"),
            external_item_ref: bilibi_agent_api::text_field(line, "external_item_ref"),
            quantity: bilibi_agent_api::text_field(line, "quantity"),
            unit: bilibi_agent_api::text_field(line, "unit"),
            unit_price: bilibi_agent_api::text_field(line, "unit_price"),
            tax_code_id: line["tax_code_id"].as_i64(),
        })
        .collect()
}

fn request_lines(input: &Value) -> Vec<NewRequestLine> {
    input["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| NewRequestLine {
            description: bilibi_agent_api::text_field(line, "description"),
            external_item_ref: bilibi_agent_api::text_field(line, "external_item_ref"),
            quantity: bilibi_agent_api::text_field(line, "quantity"),
            unit: bilibi_agent_api::text_field(line, "unit"),
        })
        .collect()
}

fn return_input(input: &Value) -> bilibi_agent_api::Result<NewGoodsReturn> {
    let lines = input["lines"].as_array().into_iter().flatten().map(|line| {
        Ok(ReturnLineInput {
            order_line_id: integer(line, "order_line_id")?,
            quantity: bilibi_agent_api::text_field(line, "quantity"),
        })
    });
    Ok(NewGoodsReturn {
        order_id: input["order_id"].as_i64(),
        reason: bilibi_agent_api::text_field(input, "reason"),
        lines: lines.collect::<bilibi_agent_api::Result<_>>()?,
    })
}

struct PriceSave;
impl WriteHandler for PriceSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_lock(client, scope, integer(input, "company_id")?, CONFIGURE).await?;
            Ok(json!({ "summary": "Save a supplier price agreement", "company_id": input["company_id"], "price_agreement_id": input["price_agreement_id"] }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = integer(input, "company_id")?;
            lock_company(tx, scope, company_id, CONFIGURE).await?;
            let outcome = if let Some(id) = input["price_agreement_id"].as_i64() {
                prices::update(
                    tx,
                    scope.tenant(),
                    company_id,
                    id,
                    &PriceAgreementChanges {
                        min_quantity: text_opt(input, "min_quantity"),
                        unit_price: text_opt(input, "unit_price"),
                        effective_on: text_opt(input, "effective_on"),
                        effective_until: text_opt(input, "effective_until"),
                        active: input.get("active").and_then(Value::as_bool),
                    },
                )
                .await?
            } else {
                prices::create(
                    tx,
                    scope.tenant(),
                    company_id,
                    &NewPriceAgreement {
                        supplier_id: input["supplier_id"].as_i64(),
                        external_item_ref: bilibi_agent_api::text_field(input, "external_item_ref"),
                        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
                        min_quantity: bilibi_agent_api::text_field(input, "min_quantity"),
                        unit_price: bilibi_agent_api::text_field(input, "unit_price"),
                        effective_on: bilibi_agent_api::text_field(input, "effective_on"),
                        effective_until: bilibi_agent_api::text_field(input, "effective_until"),
                        active: input["active"].as_bool().unwrap_or(true),
                    },
                )
                .await?
            };
            Ok(match outcome {
                Outcome::Saved(agreement) => {
                    json!({ "record": prices::to_json(&agreement) }).into()
                }
                Outcome::Refused(reason) => return Err(refusal(reason)),
                Outcome::CompanyArchived => return Err(archived()),
            })
        })
    }
}

struct PriceLookup;
impl ReadHandler for PriceLookup {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = integer(input, "company_id")?;
            bilibi_company::authorize_work_target(client, scope, company_id, VIEW).await?;
            let quantity = input["quantity"].as_str().unwrap_or("").trim();
            let quantity = rust_decimal::Decimal::from_str_exact(quantity)
                .map_err(|_| bilibi_database::Error::Invalid)?;
            let quote = prices::quote(
                client,
                scope.tenant(),
                company_id,
                prices::PriceAsk {
                    supplier_id: integer(input, "supplier_id")?,
                    currency_code: input["currency_code"].as_str().unwrap_or(""),
                    on: input["on"].as_str().filter(|value| !value.is_empty()),
                },
                input["external_item_ref"].as_str().unwrap_or(""),
                quantity,
            )
            .await?;
            Ok(match quote {
                Some(quote) => json!({ "price_agreement_id": quote.price_agreement_id, "unit_price": quote.unit_price.to_string() }),
                None => json!({ "unit_price": Value::Null }),
            }.into())
        })
    }
}

struct ReturnSave;
impl WriteHandler for ReturnSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_lock(client, scope, integer(input, "company_id")?, MANAGE_ORDERS).await?;
            Ok(json!({ "summary": "Save a purchase return", "return_id": input["return_id"], "order_id": input["order_id"] }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = integer(input, "company_id")?;
            lock_company(tx, scope, company_id, MANAGE_ORDERS).await?;
            let goods = return_input(input)?;
            let outcome = if let Some(id) = input["return_id"].as_i64() {
                returns::update(tx, scope, company_id, id, &goods).await?
            } else {
                returns::create(tx, scope, company_id, &goods).await?
            };
            Ok(match outcome {
                Outcome::Saved(goods) => json!({ "record": returns::to_json(&goods) }).into(),
                Outcome::Refused(reason) => return Err(refusal(reason)),
                Outcome::CompanyArchived => return Err(archived()),
            })
        })
    }
}

struct ReturnAct(&'static str, &'static str);
impl WriteHandler for ReturnAct {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_lock(client, scope, integer(input, "company_id")?, self.1).await?;
            Ok(json!({ "summary": self.0, "return_id": input["return_id"] }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = integer(input, "company_id")?;
            let return_id = integer(input, "return_id")?;
            lock_company(tx, scope, company_id, self.1).await?;
            let outcome = match self.0 {
                "submit" => returns::submit(tx, scope, company_id, return_id).await?,
                "cancel" => returns::cancel(tx, scope, company_id, return_id).await?,
                "post" => {
                    let row = tx.sql().query_opt(
                        "SELECT order_id FROM supply_chain_purchasing_returns WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&scope.tenant(), &company_id, &return_id],
                    ).await.map_err(bilibi_database::Error::from)?;
                    let Some(row) = row else {
                        return Err(refusal(crate::Refusal::ReturnNotFound));
                    };
                    let order_id: i64 = row.try_get(0).map_err(bilibi_database::Error::from)?;
                    let earlier = crate::order_events::before(tx, company_id, order_id).await?;
                    match returns::post(tx, scope, company_id, return_id).await? {
                        Outcome::Saved(posted) => {
                            crate::order_events::publish(
                                events()?,
                                tx,
                                company_id,
                                earlier,
                                &Outcome::Saved(posted.order),
                            )
                            .await?;
                            Outcome::Saved(posted.goods)
                        }
                        Outcome::Refused(reason) => Outcome::Refused(reason),
                        Outcome::CompanyArchived => Outcome::CompanyArchived,
                    }
                }
                _ => return Err(bilibi_database::Error::Invalid.into()),
            };
            Ok(match outcome {
                Outcome::Saved(goods) => json!({ "record": returns::to_json(&goods) }).into(),
                Outcome::Refused(reason) => return Err(refusal(reason)),
                Outcome::CompanyArchived => return Err(archived()),
            })
        })
    }
}

struct RequestSave;
impl WriteHandler for RequestSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_lock(
                client,
                scope,
                integer(input, "company_id")?,
                MANAGE_REQUESTS,
            )
            .await?;
            let _ = custom_fields(input)?;
            Ok(
                json!({ "summary": "Save a purchase request", "request_id": input["request_id"] })
                    .into(),
            )
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = integer(input, "company_id")?;
            lock_company(tx, scope, company_id, MANAGE_REQUESTS).await?;
            let fields = custom_fields(input)?;
            let outcome = if let Some(id) = input["request_id"].as_i64() {
                requests::update(
                    tx,
                    scope,
                    company_id,
                    id,
                    &RequestChanges {
                        title: text_opt(input, "title"),
                        justification: text_opt(input, "justification"),
                        needed_on: text_opt(input, "needed_on"),
                        lines: input
                            .get("lines")
                            .and_then(Value::as_array)
                            .map(|_| request_lines(input)),
                        custom_fields: fields,
                    },
                )
                .await?
            } else {
                requests::create(
                    tx,
                    scope,
                    company_id,
                    &NewRequest {
                        title: bilibi_agent_api::text_field(input, "title"),
                        justification: bilibi_agent_api::text_field(input, "justification"),
                        needed_on: bilibi_agent_api::text_field(input, "needed_on"),
                        lines: request_lines(input),
                        custom_fields: fields,
                    },
                )
                .await?
            };
            Ok(match outcome {
                Outcome::Saved(request) => json!({ "record": requests::to_json(&request) }).into(),
                Outcome::Refused(reason) => return Err(refusal(reason)),
                Outcome::CompanyArchived => return Err(archived()),
            })
        })
    }
}

struct OrderSave;
impl WriteHandler for OrderSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_lock(client, scope, integer(input, "company_id")?, MANAGE_ORDERS).await?;
            let _ = custom_fields(input)?;
            Ok(json!({ "summary": "Save a purchase order. A blank unit price uses the supplier price agreement.", "order_id": input["order_id"] }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = integer(input, "company_id")?;
            lock_company(tx, scope, company_id, MANAGE_ORDERS).await?;
            let fields = custom_fields(input)?;
            let lines = order_lines(input);
            let outcome = if let Some(id) = input["order_id"].as_i64() {
                order_lifecycle::update(
                    tx,
                    scope,
                    company_id,
                    id,
                    &OrderChanges {
                        supplier_id: input.get("supplier_id").and_then(Value::as_i64),
                        currency_code: text_opt(input, "currency_code"),
                        reference: text_opt(input, "reference"),
                        notes: text_opt(input, "notes"),
                        expected_on: text_opt(input, "expected_on"),
                        lines: input.get("lines").and_then(Value::as_array).map(|_| lines),
                        custom_fields: fields,
                    },
                )
                .await?
            } else {
                order_lifecycle::create(
                    tx,
                    scope,
                    company_id,
                    &NewOrder {
                        supplier_id: input["supplier_id"].as_i64(),
                        currency_code: bilibi_agent_api::text_field(input, "currency_code"),
                        reference: bilibi_agent_api::text_field(input, "reference"),
                        notes: bilibi_agent_api::text_field(input, "notes"),
                        expected_on: bilibi_agent_api::text_field(input, "expected_on"),
                        lines,
                        custom_fields: fields,
                    },
                )
                .await?
            };
            Ok(match outcome {
                Outcome::Saved(order) => json!({ "record": crate::orders::to_json(&order) }).into(),
                Outcome::Refused(reason) => return Err(refusal(reason)),
                Outcome::CompanyArchived => return Err(archived()),
            })
        })
    }
}

fn price_input() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "price_agreement_id":{"type":"integer","minimum":1,"description":"Present when updating."},
        "supplier_id":{"type":"integer","minimum":1},
        "external_item_ref":{"type":"string","maxLength":100},
        "currency_code":{"type":"string","maxLength":3,"description":"Three letters."},
        "min_quantity":{"type":"string"},
        "unit_price":{"type":"string"},
        "effective_on":{"type":"string","description":"YYYY-MM-DD"},
        "effective_until":{"type":"string","description":"YYYY-MM-DD; blank or omitted means open-ended."},
        "active":{"type":"boolean"}
    }})
}

inventory::submit! { Contribution::new(DEFINITIONS, "supply_chain/purchasing.enhancements", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: PRICE_SAVE, title: "Save a supplier price agreement", summary: "Create or update an effective-dated unit price for one supplier, item, currency and minimum quantity.", keywords: &["price", "agreement", "supplier"], capability: CONFIGURE, input: price_input, output: || json!({"type":"object"}), handler: Handler::SafeWrite(&PriceSave), channels: Channels::Every, step_up: &[] },
        Operation { key: PRICE_LOOKUP, title: "Look up a supplier price", summary: "The unit price a blank purchase order line takes from an active agreement.", keywords: &["price", "lookup"], capability: VIEW, input: || json!({"type":"object","required":["company_id","supplier_id","currency_code","external_item_ref","quantity"],"properties":{"company_id":{"type":"integer"},"supplier_id":{"type":"integer"},"currency_code":{"type":"string"},"external_item_ref":{"type":"string"},"quantity":{"type":"string"},"on":{"type":"string","description":"YYYY-MM-DD. Omit to use today (UTC)."}}}), output: || json!({"type":"object"}), handler: Handler::Read(&PriceLookup), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_SAVE, title: "Save a purchase return", summary: "Draft a return of received goods, or replace the lines of a draft return.", keywords: &["return", "debit"], capability: MANAGE_ORDERS, input: || json!({"type":"object","required":["company_id","reason","lines"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"},"order_id":{"type":"integer"},"reason":{"type":"string","maxLength":500},"lines":{"type":"array","items":{"type":"object","required":["order_line_id","quantity"],"properties":{"order_line_id":{"type":"integer"},"quantity":{"type":"string"}}}}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnSave), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_SUBMIT, title: "Submit a purchase return", summary: "Submit a draft purchase return so someone else can post it.", keywords: &["return", "submit"], capability: MANAGE_ORDERS, input: || json!({"type":"object","required":["company_id","return_id"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnAct("submit", MANAGE_ORDERS)), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_POST, title: "Post a purchase return", summary: "Post a submitted return and reduce received quantity. The submitter cannot post it. A closed order reopens.", keywords: &["return", "post"], capability: APPROVE_ORDERS, input: || json!({"type":"object","required":["company_id","return_id"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnAct("post", APPROVE_ORDERS)), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_CANCEL, title: "Cancel a purchase return", summary: "Cancel a draft or submitted purchase return. A posted return stays posted.", keywords: &["return", "cancel"], capability: MANAGE_ORDERS, input: || json!({"type":"object","required":["company_id","return_id"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnAct("cancel", MANAGE_ORDERS)), channels: Channels::Every, step_up: &[] },
        Operation { key: REQUEST_SAVE, title: "Save a purchase request", summary: "Create a purchase request or update a draft, including a patch of custom field values.", keywords: &["request", "requisition", "custom"], capability: MANAGE_REQUESTS, input: || json!({"type":"object","required":["company_id","title"],"properties":{"company_id":{"type":"integer"},"request_id":{"type":"integer"},"title":{"type":"string"},"justification":{"type":"string"},"needed_on":{"type":"string"},"custom_fields":{"type":"object"},"lines":{"type":"array","items":{"type":"object","properties":{"description":{"type":"string","maxLength":500},"external_item_ref":{"type":"string","maxLength":100},"quantity":{"type":"string","maxLength":100},"unit":{"type":"string","maxLength":20}}}}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&RequestSave), channels: Channels::Every, step_up: &[] },
        Operation { key: ORDER_SAVE, title: "Save a purchase order", summary: "Create a purchase order or update a draft. Leave unit_price blank to use the supplier price agreement.", keywords: &["order", "price", "custom"], capability: MANAGE_ORDERS, input: || json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer"},"order_id":{"type":"integer"},"supplier_id":{"type":"integer"},"currency_code":{"type":"string"},"reference":{"type":"string"},"notes":{"type":"string"},"expected_on":{"type":"string"},"custom_fields":{"type":"object"},"lines":{"type":"array","items":{"type":"object","properties":{"description":{"type":"string"},"external_item_ref":{"type":"string"},"quantity":{"type":"string"},"unit":{"type":"string"},"unit_price":{"type":"string","description":"Blank uses the supplier price agreement."},"tax_code_id":{"type":"integer"}}}}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&OrderSave), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[Guide {
        key: "supply_chain.purchasing.buying",
        title: "Prices, returns and custom fields",
        summary: "Supplier prices fill a blank order line. Returns send received goods back. Custom fields belong to the tenant.",
        keywords: &["price", "return", "custom"],
        capability: VIEW,
        body: "Leave a purchase order line unit_price blank to take the supplier price agreement: the active price for that supplier, item reference, currency and date whose minimum quantity is the greatest one still at or below the ordered quantity. A typed price is kept. Save agreements with supply_chain.purchasing.price_agreement.save and read one price with supply_chain.purchasing.price.lookup. Omit `on` to use today (UTC).\n\nA purchase return names current lines of a partially received or closed order. The quantity plus other draft and submitted returns cannot pass the received quantity. Submit it, then someone other than the submitter posts it. Posting reduces received quantity. A closed order reopens to partially received. A posted return is final.\n\ncustom_fields on request.save and order.save is a patch for record types purchase_request and purchase_order. An empty object or a missing object keeps the stored values. A null value clears one key. Unknown keys are refused. Do not invent keys.",
    }],
}) }
