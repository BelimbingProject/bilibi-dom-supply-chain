//! Email only the reviewed supplier and revision. No caller-supplied destination.
use super::{
    guard, orders,
    support::{archived, check_revision, db, id, review_record, sql_refusal},
};
use crate::{
    order_email::{Delivery, Review, DELIVERY, PENDING, TRIED},
    Order, MANAGE_ORDERS,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::{Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use tokio_postgres::Transaction;

pub(crate) const KEY: &str = "supply_chain.purchasing.order.email";
pub(crate) struct OrderEmail;
const SEND: bilibi_agent_api::Outbound = bilibi_agent_api::Outbound {
    destination: "Supplier email",
    data: &[
        "buyer",
        "supplier",
        "order_number",
        "amendment",
        "expected_delivery",
        "description",
        "quantity",
        "unit",
        "unit_price",
        "line_total",
        "tax",
        "currency",
        "subtotal",
        "total",
        "reply_to",
    ],
};

fn outbound_data(has_reply_to: bool) -> Vec<String> {
    SEND.data
        .iter()
        .filter(|&&f| f != "reply_to" || has_reply_to)
        .map(|f| (*f).into())
        .collect()
}

impl bilibi_agent_api::WriteHandler for OrderEmail {
    fn owner(&self) -> &'static str {
        crate::MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn page(&self) -> Option<bilibi_agent_api::ResultPage> {
        Some(bilibi_agent_api::ResultPage::record_input(
            "/supply-chain/purchase-orders/{id}",
            "/order_id",
        ))
    }
    fn outbound(&self) -> Option<&'static bilibi_agent_api::Outbound> {
        Some(&SEND)
    }
    fn resolve_outbound<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> bilibi_agent_api::OutboundFuture<'a> {
        Box::pin(async move {
            let review = preview(client, scope, input).await?;
            Ok(bilibi_agent_api::OutboundSend {
                destination: review["to"]
                    .as_str()
                    .ok_or_else(|| db(Error::Internal))?
                    .into(),
                data: outbound_data(review["reply_to"].as_str().is_some()),
            })
        })
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> bilibi_agent_api::OperationFuture<'a> {
        Box::pin(async move { preview(client, scope, input).await.map(Into::into) })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> bilibi_agent_api::OperationFuture<'a> {
        Box::pin(commit(tx, scope, input))
    }
}
pub(crate) static EMAIL: OrderEmail = OrderEmail;

pub(crate) fn schema() -> Value {
    let mut schema = orders::send_schema();
    schema["properties"]["expected"] = json!({"type":"string","maxLength":64,"description":"Copy expected from the email preview to send this exact order and recipient."});
    schema
}

fn delivery() -> Result<&'static Delivery> {
    DELIVERY
        .get()
        .map(AsRef::as_ref)
        .ok_or_else(|| db(Error::Internal))
}

async fn checked(sql: &Transaction<'_>, scope: &Scope, input: &Value) -> Result<(Order, Review)> {
    let o = crate::orders::get(sql, scope, id(input, "company_id")?, id(input, "order_id")?)
        .await
        .map_err(db)?
        .ok_or(bilibi_agent_api::Error::NotFound)?;
    check_revision(input, &orders::revision(&o))?;
    let mail = sql_refusal(scope, delivery()?.review(sql, scope, &o).await.map_err(db)?)?;
    if input
        .get("expected")
        .is_some_and(|e| e.as_str() != Some(mail.expected.as_str()))
    {
        return Err(db(Error::Conflict));
    }
    Ok((o, mail))
}

async fn preview(client: &dyn OperationClient, scope: &Scope, input: &Value) -> Result<Value> {
    let mut result = review_record(
        client,
        scope,
        input,
        MANAGE_ORDERS,
        "Email purchase order",
        "order_id",
    )
    .await?;
    let (order, mail) = checked(
        client.transaction().ok_or_else(|| db(Error::Internal))?,
        scope,
        input,
    )
    .await?;
    result["order_number"] = json!(order.order_number);
    result["supplier"] = json!(order.supplier.map(|s| s.name));
    result["total"] = json!(mail.total);
    if mail.tried {
        result["warning"] = json!(TRIED);
    }
    result["to"] = json!(mail.message.to[0].email);
    result["reply_to"] = json!(mail.message.reply_to.as_ref().map(|a| &a.email));
    result["reply_to_name"] = json!(mail.reply_to_name);
    result["subject"] = json!(mail.message.subject);
    result["body"] = json!(mail.message.text);
    result["expected"] = json!(mail.expected);
    Ok(result)
}

async fn commit(tx: &mut MutationTransaction<'_>, scope: &Scope, input: &Value) -> Result<Output> {
    if !guard::open(tx, scope, id(input, "company_id")?, MANAGE_ORDERS)
        .await
        .map_err(db)?
    {
        return Err(archived());
    }
    let (order, mail) = checked(tx.sql(), scope, input).await?;
    if input["expected"].as_str() != Some(mail.expected.as_str()) {
        return Err(bilibi_agent_api::invalid(
            "expected",
            "Review the email before sending it.",
        ));
    }
    let result = json!({"record":{"order_id":order.id,"to":mail.message.to[0].email,"email_status":PENDING}});
    delivery()?
        .enqueue(tx, scope, &order, mail)
        .await
        .map_err(db)?;
    Ok(result.into())
}

#[cfg(test)]
mod tests {
    use bilibi_agent_api::WriteHandler;

    #[test]
    fn outbound_declares_reply_to_when_present() {
        let outbound = super::EMAIL.outbound().expect("outbound declaration");
        assert!(outbound.data.contains(&"reply_to"));
        assert!(super::outbound_data(true).iter().any(|f| f == "reply_to"));
        assert!(!super::outbound_data(false).iter().any(|f| f == "reply_to"));
    }
}
