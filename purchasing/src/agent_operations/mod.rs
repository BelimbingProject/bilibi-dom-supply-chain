//! Purchasing operations shared by the browser and AI Connect. Each write
//! runs on the plan's audited transaction.
mod catalog;
pub(crate) mod email;
pub(super) mod guard;
pub(crate) mod orders;
mod reads;
mod refresh_suppliers;
pub(crate) mod requests;
pub(crate) mod suppliers;
pub(super) mod support;

use crate::{
    order_changes, orders as order_rows, Order, OrderAmendment, Outcome, Purchasing, Refusal,
    MANAGE_ORDERS, MODULE,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Guide, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_events::Events;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

// Static handlers have no service argument. Bind the installed Events service
// once at boot (Core Company's pattern), never a pool or a second transaction.
pub(crate) const AMEND: &str = "supply_chain.purchasing.order.amend";

static EVENTS: OnceLock<Arc<Events>> = OnceLock::new();
static PARTIES: OnceLock<Arc<bilibi_tenancy::PartyProofs>> = OnceLock::new();
static MEDIA: OnceLock<Arc<bilibi_media::Media>> = OnceLock::new();
pub(crate) fn bind(
    events: Arc<Events>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    media: Arc<bilibi_media::Media>,
) -> bilibi_module_registry::Result<()> {
    EVENTS.set(events).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate purchasing agent binding".into())
    })?;
    PARTIES.set(parties).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate purchasing party binding".into())
    })?;
    MEDIA.set(media).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate purchasing media binding".into())
    })
}

pub(crate) fn media() -> bilibi_agent_api::Result<&'static Arc<bilibi_media::Media>> {
    MEDIA
        .get()
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

pub(crate) fn parties() -> bilibi_agent_api::Result<&'static Arc<bilibi_tenancy::PartyProofs>> {
    PARTIES
        .get()
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

pub(crate) fn events() -> bilibi_agent_api::Result<&'static Arc<Events>> {
    EVENTS
        .get()
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

/// Field errors for agent callers. Web-channel amendments use
/// [`scoped_refusal`]: an invalid record stays a field map, and every other
/// web refusal is one sentence.
pub(crate) fn refusal(refusal: Refusal) -> Error {
    match refusal {
        Refusal::Invalid(errors) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for error in errors {
                let field = error.line.map_or_else(
                    || error.field.to_owned(),
                    |line| format!("lines.{}.{}", line - 1, error.field),
                );
                fields.entry(field).or_default().push(error.message);
            }
            Error::InvalidInput(fields)
        }
        Refusal::OrderNotFound | Refusal::ReturnNotFound => Error::NotFound,
        other => Error::InvalidInput(BTreeMap::from([(
            if matches!(other, Refusal::NoLines) {
                "lines"
            } else {
                "order_id"
            }
            .into(),
            vec![other.text()],
        )])),
    }
}

fn scoped_refusal(scope: &Scope, reason: Refusal) -> Error {
    if scope.channel() == bilibi_tenancy::Channel::Web || matches!(reason, Refusal::Invalid(_)) {
        support::refusal(scope, reason)
    } else {
        refusal(reason)
    }
}
pub(crate) fn archived() -> Error {
    Error::InvalidInput(BTreeMap::from([(
        "company_id".into(),
        vec!["This company is archived; nothing in it can change.".into()],
    )]))
}
pub(crate) fn integer(input: &Value, field: &str) -> bilibi_agent_api::Result<i64> {
    input[field]
        .as_i64()
        .ok_or(bilibi_database::Error::Invalid.into())
}
fn count(input: &Value) -> bilibi_agent_api::Result<i32> {
    integer(input, "expected_amendment_count")?
        .try_into()
        .map_err(|_| bilibi_database::Error::Invalid.into())
}
fn amendment(input: &Value) -> OrderAmendment {
    OrderAmendment {
        reason: bilibi_agent_api::text_field(input, "reason"),
        reference: input["reference"].as_str().map(str::to_owned),
        notes: input["notes"].as_str().map(str::to_owned),
        expected_on: input["expected_on"].as_str().map(str::to_owned),
        lines: orders::order_lines(&input["lines"]),
    }
}

fn record(order: &Order) -> Value {
    let mut value = order_rows::to_json(order);
    value["lines"] = json!(order
        .lines
        .iter()
        .map(|line| order_rows::priced_line_json(order.id, line))
        .collect::<Vec<_>>());
    value["subtotal"] = json!(order.subtotal.to_string());
    value["tax_total"] = json!(order.tax_total.to_string());
    value["total"] = json!(order.total.to_string());
    value
}

impl Purchasing {
    async fn preview_amendment(
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Value> {
        let company_id = integer(input, "company_id")?;
        let mut review =
            support::review(client, scope, input, MANAGE_ORDERS, "Amend purchase order").await?;
        let current =
            order_rows::amendment_current(client, scope, company_id, integer(input, "order_id")?)
                .await?
                .ok_or(Error::NotFound)?;
        if count(input)? != current.amendment_count {
            return Err(Error::Backend(bilibi_database::Error::Conflict));
        }
        let prepared = order_changes::prepare_amendment(
            client,
            scope.tenant(),
            company_id,
            &current,
            &amendment(input),
        )
        .await?
        .map_err(|reason| scoped_refusal(scope, reason))?;
        let tx = client
            .transaction()
            .ok_or_else(|| Error::Backend(bilibi_database::Error::Internal))?;
        let policy_id = if prepared.resubmitted {
            Some(
                crate::order_approval::policy_on(tx, scope, company_id)
                    .await
                    .map_err(|error| match error {
                        bilibi_database::Error::Forbidden => bilibi_agent_api::invalid("record", "Ask the company owner to confirm line changes or set up an approval rule."),
                        other => Error::Backend(other),
                    })?,
            )
        } else {
            None
        };
        let requires_approval = policy_id.unwrap_or(0) != 0;
        let pricing = crate::order_approval::amend_revision(&prepared.lines, policy_id);
        support::check_pricing(input, &pricing)?;
        let before = record(&current);
        let after_status = if !prepared.resubmitted {
            current.status.as_str()
        } else if requires_approval {
            "submitted"
        } else {
            "approved"
        };
        review["pricing_revision"] = json!(pricing);
        review["reason"] = json!(prepared.reason);
        review["replaces_all_lines"] = json!(true);
        review["requires_approval"] = json!(requires_approval);
        review["before"] = before;
        review["after"] = json!({
                "id":current.id, "order_number":current.order_number,
                "supplier_id":current.supplier_id, "currency_code":current.currency_code,
                "reference":prepared.header.reference, "notes":prepared.header.notes,
                "expected_on":prepared.header.expected_on,
                "amendment_count":current.amendment_count + 1,
                "status":after_status,
                "submitted_by_user_id":if prepared.resubmitted { Some(scope.user()) } else { current.submitted_by_user_id },
                "approved_by_user_id":if prepared.resubmitted { None } else { current.approved_by_user_id },
                "approval_cleared":prepared.resubmitted && current.approved_by_user_id.is_some(),
                "sending_cleared":prepared.resubmitted && current.sent_at.is_some(),
        });
        let after = &mut review["after"];
        if prepared.resubmitted {
            let code = &current.currency_code;
            orders::preview_order_lines(client, scope, after, &prepared.lines, code).await?;
        } else {
            // Unchanged lines keep the order's submission, and so its totals.
            orders::preview_lines(after, &prepared.lines, current.minor_units);
            after["subtotal"] = json!(current.subtotal.to_string());
            after["tax_total"] = json!(current.tax_total.to_string());
            after["total"] = json!(current.total.to_string());
        }
        for line in after["lines"].as_array_mut().into_iter().flatten() {
            line["received_quantity"] = json!("0");
        }
        Ok(review)
    }
}

struct Amend;
impl WriteHandler for Amend {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            Purchasing::preview_amendment(client, scope, input)
                .await
                .map(Into::into)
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
            let outcome = Purchasing::amend_order_in(
                EVENTS.get().ok_or(bilibi_database::Error::Internal)?,
                tx,
                scope,
                company_id,
                integer(input, "order_id")?,
                &amendment(input),
                count(input)?,
                input.get("expected_pricing").and_then(Value::as_str),
            )
            .await
            .map_err(|error| match error {
                bilibi_database::Error::Conflict => {
                    Error::Backend(bilibi_database::Error::Conflict)
                }
                bilibi_database::Error::NotFound => Error::NotFound,
                other => other.into(),
            })?;
            match outcome {
                Outcome::Saved(order) => Ok(json!({"record": record(&order)}).into()),
                Outcome::Refused(reason) => Err(scoped_refusal(scope, reason)),
                Outcome::CompanyArchived => Err(archived()),
            }
        })
    }
}

fn schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","order_id","expected_amendment_count","reason","lines"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "order_id":{"type":"integer","minimum":1},
        "expected_amendment_count":{"type":"integer","minimum":0,"maximum":2147483646,"description":"Current amendment_count; stale counts are refused."},
        "expected_pricing":{"type":"string","description":"Optional pricing_revision from a prior preview; when supplied, commit refuses if tax rates or agreement prices changed."},
        "reason":{"type":"string","maxLength":500},
        "reference":{"type":"string","maxLength":100,"description":"Omit to keep; blank clears."},
        "notes":{"type":"string","maxLength":1000,"description":"Omit to keep; blank clears."},
        "expected_on":{"type":"string","maxLength":10,"description":"YYYY-MM-DD; omit to keep, blank clears."},
        "lines":{"type":"array","description":"Complete replacement lines, at least one. Even unchanged lines receive new identities.","items":{
            "type":"object","additionalProperties":false,"required":["description","quantity","unit","unit_price"],"properties":{
                "description":{"type":"string","maxLength":500},
                "external_item_ref":{"type":"string","maxLength":100},
                "quantity":{"type":"string","maxLength":100,"description":"Positive exact decimal, at most four decimal places."},
                "unit":{"type":"string","maxLength":20},
                "unit_price":{"type":"string","maxLength":100,"description":"Nonnegative exact decimal, at most four decimal places."},
                "requested_on":{"type":"string","maxLength":10,"description":"YYYY-MM-DD. Omit to keep for the same goods on this line, blank clears."},
                "confirmed_on":{"type":"string","maxLength":10,"description":"YYYY-MM-DD. Omit to keep for the same goods on this line, blank clears."},
                "unit_weight":{"type":"string","maxLength":100,"description":"Optional nonnegative exact decimal, at most four decimal places."},
                "tax_code_id":{"type":"integer","minimum":1,"description":"Active tax code of this company; omit for no tax."}
            }
        }}
    }})
}

inventory::submit! { Contribution::new(DEFINITIONS, "supply_chain/purchasing.agent", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[Operation {
        key: AMEND, title: "Amend a purchase order",
        summary: "Amend an approved, sent or returned amended purchase order with a reason and complete replacement lines.",
        keywords: &["purchase", "order", "amend", "amendment", "supplier"],
        capability: MANAGE_ORDERS, input: schema,
        output: || json!({"type":"object","description":"Amended record with status, amendment_count, current lines, exact decimal totals and lifecycle actors."}),
        handler: Handler::SafeWrite(&Amend),
        // Every door, no step-up: no door-specific facility is needed, and
        // Supply Chain declares no Base Step-up operation (Bilimbi has none).
        channels: Channels::Every, step_up: &[],
    }],
    guides: &[Guide {
        key: "supply_chain.purchasing.order", title: "Purchase order amendments",
        summary: "Review and commit amendments from the purchase order page or an agent.",
        keywords: &["purchase", "order", "amendment", "approval"], capability: MANAGE_ORDERS,
        body: "Use supply_chain.purchasing.order.amend for approved, sent or returned amended purchase orders. Supply company_id, order_id, the current expected_amendment_count, a reason and every replacement line. Never infer company wording, currency, units or tax codes. Quantities and unit prices are exact decimal strings. Optional reference, notes and expected_on preserve their current values when omitted; blank clears them. For the same goods at the same line number, omitted requested_on and confirmed_on keep their dates. Blank clears a date. Omitting a line's tax_code_id removes tax. Supplier, currency and request link cannot change.\n\nPreview through /api/v1 or /mcp, show the full review to the person and wait for explicit approval before writing the same operations. Direct calls do not write. The review shows normalized header facts, current line identities, resolved tax rates, replacement lines and whether Workflow approval is required. Every amendment supersedes all current lines, even when their values are unchanged. Changing any line's description, item reference, quantity, unit, price, weight or tax requires direct.approve to confirm the revision when the company has no published purchase-order approval rule, or submits it to Workflow when a rule is published. Header-only changes on approved or sent orders preserve status.\n\nPreview is not a reservation: order, tax, approval-rule, company or permission changes can require a fresh review. Pass pricing_revision from preview as expected_pricing to fence tax rates, agreement prices and the approval rule. Do not put two amendments to the same order in one write: the count precondition refuses the second and rolls back the whole write. Partially received orders cannot be amended; close them short instead. Refusals change nothing.",
    }],
}) }
