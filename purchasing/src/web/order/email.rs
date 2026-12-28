//! Keep the reviewed address and fingerprint server-side through confirmation.
use super::super::render;
use super::{Action, Db, Error, Order, OrderPage, Pending, Result, Scope};
use crate::agent_operations::{email, orders, suppliers};
use bilibi_agent_api::page::Call;
use bilibi_ui::{Button, ButtonVariant, Html};
use serde_json::{json, Value};

impl OrderPage {
    /// The header's email action: send, give the missing address, or check
    /// on an email already on its way.
    pub(super) fn email_button(&self) -> Result<Html> {
        if self.email.pending {
            return render(&Button {
                id: "order-email-refresh",
                event: "refresh_email",
                body: Html::text("Check email status"),
                ..Button::default()
            });
        }
        let Some(order) = self
            .order
            .as_ref()
            .filter(|order| self.can_manage && order.status == crate::OrderStatus::Approved)
        else {
            return Ok(Html::EMPTY);
        };
        match crate::order_email::recipient(order) {
            Ok(_) => render(&Button {
                id: "order-email",
                variant: ButtonVariant::Primary,
                event: "transition",
                name: "action",
                value: Action::Email.key(),
                body: Html::text("Email supplier"),
                ..Button::default()
            }),
            // The address is asked for below, with the other actions.
            Err(crate::Refusal::SupplierEmail) if self.can_manage_suppliers => render(&Button {
                id: "order-email-address",
                variant: ButtonVariant::Primary,
                href: "#supplier-email",
                body: Html::text("Email supplier"),
                ..Button::default()
            }),
            Err(_) => Ok(Html::EMPTY),
        }
    }

    pub(super) async fn review_email(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        order: &Order,
    ) -> Result<()> {
        self.pending = None;
        self.flash = Default::default();
        let revision = orders::revision(order);
        let call = Call {
            scope,
            credential,
            service: crate::contributions::PAGES,
            event: "transition",
            contract: email::KEY,
        };
        let input =
            json!({"company_id":order.company_id,"order_id":order.id,"expected_revision":revision});
        match self.core.contracts.preview(db, &call, input).await {
            Ok(response) if response["valid"] == true => {
                let preview = &response["results"][0]["preview"]["result"];
                self.pending = Some(Pending {
                    action: Action::Email,
                    revision: Some(revision),
                    expected: Some(preview["expected"].as_str().ok_or(Error::Internal)?.into()),
                    email: Some(question(preview).ok_or(Error::Internal)?),
                    reason: String::new(),
                });
            }
            Ok(response) => {
                let error = &response["results"][0]["error"];
                self.flash.error(
                    error["fields"]["record"][0]
                        .as_str()
                        .unwrap_or("Refresh the order and check the supplier’s email."),
                )
            }
            Err(bilibi_agent_api::Error::Backend(
                error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
            )) => return Err(error),
            Err(_) => self
                .flash
                .error("Refresh the order and check the supplier’s email."),
        }
        Ok(())
    }

    pub(super) async fn save_email(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        email: &str,
    ) -> Result<()> {
        self.pending = None;
        if !self.can_manage_suppliers || !self.can_manage {
            self.flash.forbidden("change the supplier’s email");
            return Ok(());
        }
        let Some(order) = &self.order else {
            return Ok(());
        };
        if order.status != crate::OrderStatus::Approved
            || !matches!(
                crate::order_email::recipient(order),
                Err(crate::Refusal::SupplierEmail)
            )
        {
            self.flash.error(bilibi_ui::stale_record());
            return Ok(());
        }
        let input = json!({"company_id":order.company_id,"supplier_id":order.supplier_id,"email":email,
            "expected_email":order.supplier.as_ref().and_then(|s|s.email.as_deref()).unwrap_or_default()});
        match super::super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "supplier_email",
            suppliers::UPDATE,
            input,
        )
        .await?
        {
            Ok(_) => {
                let order = order.clone();
                self.review_email(db, scope, credential, &order).await?;
            }
            Err(message) => self.flash.error(message),
        }
        Ok(())
    }
}

/// Every fact of the confirmation comes from the one preview it will commit.
fn question(preview: &Value) -> Option<(String, String)> {
    let to = preview["to"].as_str()?;
    let mut detail = vec![match preview["reply_to"].as_str() {
        Some(reply) => match preview["reply_to_name"].as_str().filter(|n| !n.is_empty()) {
            Some(name) => format!("{to}. Replies go to {name} ({reply})"),
            None => format!("{to}. Replies go to {reply}"),
        },
        None => format!(
            "{to}. Replies go to a no-reply address, because no work email is available for you or the order’s creator at this company"
        ),
    }];
    detail.extend(preview["warning"].as_str().map(str::to_owned));
    Some((
        format!(
            "Email purchase order #{} for {} to {}?",
            preview["order_number"].as_i64()?,
            preview["total"].as_str()?,
            preview["supplier"].as_str()?,
        ),
        detail.join(". ").trim_end_matches('.').to_owned() + ".",
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn confirmation_names_reply_to_display_name_and_fallback() {
        let (_, detail) = super::question(&json!({
            "order_number": 7,
            "total": "28.50 MYR",
            "supplier": "Brass Works",
            "to": "orders@example.test",
            "reply_to": "ada@example.test",
            "reply_to_name": "Ada Tan"
        }))
        .unwrap();
        assert_eq!(
            detail,
            "orders@example.test. Replies go to Ada Tan (ada@example.test)."
        );

        let (_, detail) = super::question(&json!({
            "order_number": 7,
            "total": "28.50 MYR",
            "supplier": "Brass Works",
            "to": "orders@example.test",
            "reply_to": "ada@example.test",
            "reply_to_name": null
        }))
        .unwrap();
        assert_eq!(
            detail,
            "orders@example.test. Replies go to ada@example.test."
        );

        let (_, detail) = super::question(&json!({
            "order_number": 7,
            "total": "28.50 MYR",
            "supplier": "Brass Works",
            "to": "orders@example.test",
            "reply_to": null
        }))
        .unwrap();
        assert_eq!(
            detail,
            "orders@example.test. Replies go to a no-reply address, because no work email is available for you or the order’s creator at this company."
        );
    }
}
