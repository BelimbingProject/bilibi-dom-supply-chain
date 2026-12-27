//! Keep the reviewed address and fingerprint server-side through confirmation.
use super::{Action, Db, Error, Order, OrderPage, Pending, Result, Scope};
use crate::agent_operations::{email, orders, suppliers};
use bilibi_agent_api::page::Call;
use serde_json::json;

impl OrderPage {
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
                    reason: preview["to"].as_str().ok_or(Error::Internal)?.into(),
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
        if !self.can_configure || !self.can_manage {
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
