//! Reviewed operations for price agreements, price lookup and purchase returns.
//! Each commit calls the same private writes the pages reach through these
//! operations, on the plan's transaction.
use crate::agent_operations::guard::open;
use crate::agent_operations::support::{archived, db, review};
use crate::agent_operations::{events, integer, refusal};
use crate::{
    prices, returns, NewGoodsReturn, NewPriceAgreement, Outcome, PriceAgreementChanges,
    ReturnLineInput, APPROVE_ORDERS, CONFIGURE, MANAGE_ORDERS, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Guide, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const PRICE_SAVE: &str = "supply_chain.purchasing.price_agreement.save";
pub(crate) const PRICE_LOOKUP: &str = "supply_chain.purchasing.price.lookup";
pub(crate) const RETURN_SAVE: &str = "supply_chain.purchasing.return.save";
pub(crate) const RETURN_SUBMIT: &str = "supply_chain.purchasing.return.submit";
pub(crate) const RETURN_POST: &str = "supply_chain.purchasing.return.post";
pub(crate) const RETURN_CANCEL: &str = "supply_chain.purchasing.return.cancel";

fn text_opt(input: &Value, field: &str) -> Option<String> {
    input.get(field).and_then(Value::as_str).map(str::to_owned)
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
            let mut reviewed = review(
                client,
                scope,
                input,
                CONFIGURE,
                "Save a supplier price agreement",
            )
            .await?;
            reviewed["price_agreement_id"] = input["price_agreement_id"].clone();
            Ok(reviewed.into())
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
            if !open(tx, scope, company_id, CONFIGURE).await.map_err(db)? {
                return Err(archived());
            }
            let outcome = if let Some(id) = input["price_agreement_id"].as_i64() {
                prices::update(
                    tx,
                    scope.tenant(),
                    company_id,
                    id,
                    &PriceAgreementChanges {
                        min_quantity: text_opt(input, "min_quantity"),
                        max_quantity: text_opt(input, "max_quantity"),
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
                        max_quantity: bilibi_agent_api::text_field(input, "max_quantity"),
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
            crate::authorize(client, scope, company_id, VIEW).await?;
            let quantity =
                crate::validate::quantity("quantity", input["quantity"].as_str().unwrap_or(""))
                    .map_err(|error| bilibi_agent_api::invalid(error.field, error.message))?;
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
            let quote =
                quote.map_err(|error| bilibi_agent_api::invalid(error.field, error.message))?;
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
            let mut reviewed = review(
                client,
                scope,
                input,
                MANAGE_ORDERS,
                "Save a purchase return",
            )
            .await?;
            reviewed["return_id"] = input["return_id"].clone();
            reviewed["order_id"] = input["order_id"].clone();
            Ok(reviewed.into())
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
            if !open(tx, scope, company_id, MANAGE_ORDERS)
                .await
                .map_err(db)?
            {
                return Err(archived());
            }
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
            let mut reviewed = review(client, scope, input, self.1, self.0).await?;
            reviewed["return_id"] = input["return_id"].clone();
            Ok(reviewed.into())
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
            if !open(tx, scope, company_id, self.1).await.map_err(db)? {
                return Err(archived());
            }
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
                            crate::order_events::publish_return(
                                events()?,
                                tx,
                                company_id,
                                earlier,
                                posted.goods.id,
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

fn price_input() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "price_agreement_id":{"type":"integer","minimum":1,"description":"Present when updating."},
        "supplier_id":{"type":"integer","minimum":1},
        "external_item_ref":{"type":"string","maxLength":100},
        "currency_code":{"type":"string","maxLength":3,"description":"Three letters."},
        "min_quantity":{"type":"string"},
        "max_quantity":{"type":"string","description":"The price applies below this quantity (exclusive ceiling). Blank or omitted on create is no ceiling. On update, omit to keep it; a blank value removes it."},
        "unit_price":{"type":"string"},
        "effective_on":{"type":"string","description":"YYYY-MM-DD"},
        "effective_until":{"type":"string","description":"YYYY-MM-DD. On update, omit to keep the stored date; a blank value clears it. On create, blank or omitted is open-ended."},
        "active":{"type":"boolean"}
    }})
}

inventory::submit! { Contribution::new(DEFINITIONS, "supply_chain/purchasing.enhancements", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: PRICE_SAVE, title: "Save a supplier price agreement", summary: "Create or update an effective-dated unit price for one supplier, item, currency and minimum quantity.", keywords: &["price", "agreement", "supplier"], capability: CONFIGURE, input: price_input, output: || json!({"type":"object"}), handler: Handler::SafeWrite(&PriceSave), channels: Channels::Every, step_up: &[] },
        Operation { key: PRICE_LOOKUP, title: "Look up a supplier price", summary: "The unit price a blank purchase order line takes from an active agreement.", keywords: &["price", "lookup"], capability: VIEW, input: || json!({"type":"object","additionalProperties":false,"required":["company_id","supplier_id","currency_code","external_item_ref","quantity"],"properties":{"company_id":{"type":"integer"},"supplier_id":{"type":"integer"},"currency_code":{"type":"string"},"external_item_ref":{"type":"string"},"quantity":{"type":"string"},"on":{"type":"string","description":"YYYY-MM-DD. Omit to use the company's today."}}}), output: || json!({"type":"object"}), handler: Handler::Read(&PriceLookup), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_SAVE, title: "Save a purchase return", summary: "Draft a return of received goods, or replace the lines of a draft return.", keywords: &["return", "debit"], capability: MANAGE_ORDERS, input: || json!({"type":"object","additionalProperties":false,"required":["company_id","reason","lines"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"},"order_id":{"type":"integer"},"reason":{"type":"string","maxLength":500},"lines":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["order_line_id","quantity"],"properties":{"order_line_id":{"type":"integer"},"quantity":{"type":"string"}}}}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnSave), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_SUBMIT, title: "Submit a purchase return", summary: "Submit a draft purchase return so someone else can post it.", keywords: &["return", "submit"], capability: MANAGE_ORDERS, input: || json!({"type":"object","additionalProperties":false,"required":["company_id","return_id"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnAct("submit", MANAGE_ORDERS)), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_POST, title: "Post a purchase return", summary: "Post a submitted return and reduce received quantity. The submitter cannot post it. A closed order reopens.", keywords: &["return", "post"], capability: APPROVE_ORDERS, input: || json!({"type":"object","additionalProperties":false,"required":["company_id","return_id"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnAct("post", APPROVE_ORDERS)), channels: Channels::Every, step_up: &[] },
        Operation { key: RETURN_CANCEL, title: "Cancel a purchase return", summary: "Cancel a draft or submitted purchase return. A posted return stays posted.", keywords: &["return", "cancel"], capability: MANAGE_ORDERS, input: || json!({"type":"object","additionalProperties":false,"required":["company_id","return_id"],"properties":{"company_id":{"type":"integer"},"return_id":{"type":"integer"}}}), output: || json!({"type":"object"}), handler: Handler::SafeWrite(&ReturnAct("cancel", MANAGE_ORDERS)), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[Guide {
        key: "supply_chain.purchasing.buying",
        title: "Prices, returns and custom fields",
        summary: "Supplier prices fill a blank order line. Returns send received goods back. Custom fields belong to the tenant.",
        keywords: &["price", "return", "custom"],
        capability: VIEW,
        body: "Leave a purchase order line unit_price blank to take the supplier price agreement: the active price for that supplier, item reference, currency and date whose minimum quantity is the greatest one still at or below the ordered quantity and whose maximum quantity, when set, is above it. A typed price, including zero, is kept. Save agreements with supply_chain.purchasing.price_agreement.save. List them with supply_chain.purchasing.price_agreement.list and read one with supply_chain.purchasing.price_agreement.get. Read one price with supply_chain.purchasing.price.lookup. Omit `on` to use the company's today. On an update, omit effective_until to keep the stored end date; send a blank value to leave the agreement open-ended.\n\nA purchase return names current lines of a partially received or closed order. The quantity plus other draft and submitted returns cannot pass the received quantity. Save it with supply_chain.purchasing.return.save, submit it, then someone other than the submitter posts it. List returns with supply_chain.purchasing.return.list and read one, including its lines, with supply_chain.purchasing.return.get. Posting reduces received quantity. A closed order reopens to partially received. A posted return is final.\n\ncustom_fields on supply_chain.purchasing.request.create and supply_chain.purchasing.order.create is a patch for record types purchase_request and purchase_order. Omit it or send an empty object to store nothing. A null value clears one key. Unknown keys are refused. An order created from a request starts with an empty custom_fields object. Do not invent keys.",
    }],
}) }
