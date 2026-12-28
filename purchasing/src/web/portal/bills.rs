//! The forwarder's create and edit forms use the same fields.
//! Each form owns its refused values, including its currency and shipment.
use super::{delivery_badge, freight_badge, posted, render, t, Draft, PortalPage};
use crate::{
    DeliveryStatus, FieldError, FreightBill, FreightChanges, FreightStatus, NewFreightBill,
    Outcome, PortalScope, Refusal,
};
use bilibi_database::{Db, Error, Result};
use bilibi_ui::{
    Button, ButtonVariant, Card, Choice, Combobox, Field, FlexRow, Form, Header, Html, InputKind,
};
use serde_json::Value;

impl Draft {
    fn new_bill(&self) -> std::result::Result<NewFreightBill, FieldError> {
        let notice_id = self
            .value("notice_id", "")
            .parse()
            .ok()
            .filter(|id: &i64| *id > 0)
            .ok_or_else(|| FieldError::new("notice_id", "Choose a shipment."))?;
        Ok(NewFreightBill {
            notice_id,
            currency_code: self.value("currency_code", ""),
            amount: self.value("amount", ""),
            reference: self.value("reference", ""),
            notes: self.value("notes", ""),
        })
    }

    fn bill_fields(
        &self,
        prefix: &str,
        currency: &Combobox,
        bill: Option<&FreightBill>,
    ) -> Result<Html> {
        let code = bill.map_or("", |b| b.currency_code.as_str());
        let mut fields = render(
            &currency
                .clone()
                .id(format!("{prefix}-currency"))
                .value(self.value("currency_code", code))
                .errors(self.errors("currency_code")),
        )?;
        let amount = bill.map(|bill| {
            let mut amount = bill.amount.normalize();
            amount.rescale(amount.scale().max(bill.minor_units));
            amount.to_string()
        });
        for (key, label, value) in [
            ("amount", "Amount", amount.as_deref()),
            (
                "reference",
                "Reference",
                bill.and_then(|b| b.reference.as_deref()),
            ),
            ("notes", "Notes", bill.and_then(|b| b.notes.as_deref())),
        ] {
            fields.push(&render(
                &Field::named(key)
                    .id(format!("{prefix}-{key}"))
                    .label(label)
                    .value(self.value(key, value.unwrap_or_default()))
                    .errors(self.errors(key)),
            )?);
        }
        Ok(fields)
    }
}

fn editable(bill: &FreightBill) -> bool {
    matches!(bill.status, FreightStatus::Draft | FreightStatus::Submitted)
}

impl PortalPage {
    pub(super) async fn create_bill(
        &mut self,
        db: &mut Db,
        portal: &PortalScope,
        payload: &Value,
    ) -> Result<()> {
        self.form = Draft::posted(payload);
        let outcome = match self.form.new_bill() {
            Ok(input) => match self
                .purchasing
                .portal_create_freight_bill(db, portal, &input)
                .await
            {
                Err(Error::NotFound) => Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                    "notice_id",
                    "Choose an assigned shipment.",
                )])),
                result => result?,
            },
            Err(error) => Outcome::Refused(Refusal::Invalid(vec![error])),
        };
        self.report(outcome, "saved");
        Ok(())
    }

    pub(super) async fn edit_bill(
        &mut self,
        db: &mut Db,
        portal: &PortalScope,
        payload: &Value,
    ) -> Result<()> {
        let id = posted(payload, "bill_id")
            .parse()
            .map_err(|_| Error::Invalid)?;
        let changes = FreightChanges {
            expected_version: Some(Draft::version(payload)?),
            currency_code: Some(posted(payload, "currency_code")),
            amount: Some(posted(payload, "amount")),
            reference: Some(posted(payload, "reference")),
            notes: Some(posted(payload, "notes")),
        };
        let submitting = posted(payload, "action") == "submit";
        let outcome = if submitting {
            self.purchasing
                .portal_submit_freight_bill(db, portal, id, &changes)
                .await?
        } else {
            self.purchasing
                .portal_update_freight_bill(db, portal, id, &changes)
                .await?
        };
        self.bill_refusals.remove(&id);
        let mut draft = Draft::posted(payload);
        let retain = matches!(&outcome, Outcome::Refused(Refusal::Invalid(_)));
        Self::feedback(
            &mut self.flash,
            &mut draft,
            outcome,
            if submitting { "submitted" } else { "saved" },
        );
        if retain {
            self.bill_refusals.insert(id, draft);
        }
        Ok(())
    }

    fn new_bill_form(&self) -> Result<Html> {
        let options: Vec<_> = self
            .shipments
            .iter()
            .filter(|n| {
                matches!(
                    n.status,
                    DeliveryStatus::Submitted | DeliveryStatus::Accepted
                )
            })
            .map(|n| {
                Choice::new(
                    self.qualified(n.company_id, format!("Notice #{}", n.notice_number)),
                    n.id.to_string(),
                )
                .detail(format!("PO #{}", n.order_number))
            })
            .collect();
        if options.is_empty() {
            return Ok(Html::EMPTY);
        }
        let selected = if options.len() == 1 {
            &options[0].value
        } else {
            ""
        };
        let mut fields = render(
            &Combobox::new("bill-notice", "notice_id")
                .label("Shipment")
                .value(self.form.value("notice_id", selected))
                .options(options)
                .errors(self.form.errors("notice_id")),
        )?;
        fields.push(&self.form.bill_fields("bill", &self.currency, None)?);
        render(&Card {
            id: "portal-bill-editor",
            body: render(&Form {
                id: "portal-bill-create-form",
                event: "create_bill",
                body: fields,
                actions: render(&Button {
                    id: "bill-create",
                    button_type: "submit",
                    variant: ButtonVariant::Primary,
                    body: t("Create draft bill"),
                    ..Button::default()
                })?,
                ..Form::default()
            })?,
            ..Card::default()
        })
    }

    fn edit_bill_form(&self, bill: &FreightBill) -> Result<Html> {
        let prefix = format!("bill-edit-{}", bill.id);
        let mut fields = render(
            &Field::named("bill_id")
                .id(format!("{prefix}-id"))
                .kind(InputKind::Hidden)
                .value(bill.id.to_string()),
        )?;
        let blank = Draft::default();
        let draft = self.bill_refusals.get(&bill.id).unwrap_or(&blank);
        fields.push(&draft.version_field(&format!("{prefix}-version"), bill.version)?);
        fields.push(&draft.bill_fields(&prefix, &self.currency, Some(bill))?);
        let mut actions = render(&Button {
            id: &format!("{prefix}-save"),
            button_type: "submit",
            body: t("Save bill"),
            ..Button::default()
        })?;
        if bill.status == FreightStatus::Draft {
            actions.push(&render(&Button {
                id: &format!("bill-submit-{}", bill.id),
                button_type: "submit",
                name: "action",
                value: "submit",
                variant: ButtonVariant::Primary,
                body: t("Submit"),
                ..Button::default()
            })?);
        }
        render(&Card {
            id: &prefix,
            title: &self.qualified(
                bill.company_id,
                format!(
                    "Freight bill #{} · Notice #{}",
                    bill.bill_number, bill.notice_number
                ),
            ),
            body: render(&Form {
                id: &format!("{prefix}-form"),
                event: "update_bill",
                body: fields,
                actions,
                ..Form::default()
            })?,
            ..Card::default()
        })
    }

    pub(super) fn bills_view(&self) -> Result<Html> {
        let mut body = render(&Header {
            title: t("Freight bills"),
            ..Header::default()
        })?;
        let rows = self
            .shipments
            .iter()
            .map(|notice| {
                Ok(FlexRow::new(notice.id.to_string())
                    .slot("number", t(format!("Notice #{}", notice.notice_number)))
                    .slot(
                        "order",
                        t(self
                            .qualified(notice.company_id, format!("PO #{}", notice.order_number))),
                    )
                    .slot("status", delivery_badge(notice.status)?))
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-shipments",
            "Assigned shipments",
            &[
                ("number", "Shipment"),
                ("order", "Order"),
                ("status", "Status"),
            ],
            rows,
            "No shipments assigned to you yet.",
        )?);
        if self.can_manage {
            body.push(&self.new_bill_form()?);
        }
        let rows = self
            .bills
            .iter()
            .map(|bill| {
                Ok(FlexRow::new(bill.id.to_string())
                    .slot("number", t(format!("#{}", bill.bill_number)))
                    .slot(
                        "shipment",
                        t(self
                            .qualified(bill.company_id, format!("Notice #{}", bill.notice_number))),
                    )
                    .slot(
                        "amount",
                        t(format!(
                            "{} {}",
                            bilibi_locale::money(bill.amount, bill.minor_units),
                            bill.currency_code
                        )),
                    )
                    .slot("status", freight_badge(bill.status)?))
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-bills",
            "Your freight bills",
            &[
                ("number", "Bill"),
                ("shipment", "Shipment"),
                ("amount", "Amount"),
                ("status", "Status"),
            ],
            rows,
            "No freight bills yet.",
        )?);
        if self.can_manage {
            for bill in self.bills.iter().filter(|bill| editable(bill)) {
                body.push(&self.edit_bill_form(bill)?);
            }
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bill_keeps_the_selected_shipment_and_all_entered_fields_on_refusal() {
        let mut draft = Draft::posted(&serde_json::json!({"notice_id":"42","currency_code":"EUR",
            "amount":"1.005","reference":"Bill 9","notes":"Second shipment"}));
        draft.refused(vec![FieldError::new("amount", "Too many decimal places")]);
        let input = draft.new_bill().unwrap();
        assert_eq!(input.notice_id, 42);
        assert_eq!(input.currency_code, "EUR");
        assert_eq!(input.amount, "1.005");
        assert_eq!(input.reference, "Bill 9");
        assert_eq!(input.notes, "Second shipment");
        assert_eq!(draft.errors("amount"), ["Too many decimal places"]);
        assert!(Draft::default().new_bill().is_err());
    }

    #[test]
    fn feedback_names_the_completed_portal_action() {
        let mut flash = super::super::super::Flash::default();
        let mut draft = Draft::default();
        let bill = FreightBill {
            id: 1,
            company_id: 1,
            bill_number: 7,
            notice_id: 2,
            notice_number: 3,
            forwarder_id: 4,
            forwarder_code: "FWD".into(),
            status: FreightStatus::Submitted,
            currency_code: "MYR".into(),
            minor_units: 2,
            amount: rust_decimal::Decimal::new(10000, 2),
            reference: None,
            notes: None,
            version: 2,
            submitted_at: None,
            decided_at: None,
            decision_reason: None,
            decided_by_user_id: None,
            created_by_user_id: 5,
            inserted_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            events: Vec::new(),
        };
        PortalPage::feedback(&mut flash, &mut draft, Outcome::Saved(bill), "submitted");
        assert_eq!(flash.map().success, "Freight bill #7 submitted.");
    }
}
