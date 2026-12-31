//! The new purchase order form's company: its suppliers, tax codes, currency
//! and the item fill that follows them.
use super::super::item_fill::FillTarget;
use super::super::order_currency::{apply_form, suggest, CurrencyFill};
use super::super::{or_empty, pick_company};
use super::Orders;
use bilibi_database::Result;
use bilibi_tenancy::Scope;

impl Orders {
    /// Suppliers and tax codes follow the company chosen on the draft, not the
    /// list filter. Archived companies are not writable.
    pub(super) async fn load_form_company(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if !self.can_manage || !self.creating {
            self.suppliers.clear();
            self.taxes.clear();
            self.agreements.clear();
            return Ok(());
        }
        if self.currency.options.is_empty() {
            self.currency = crate::request_approval::currencies()?
                .combobox(
                    &**db.get().await?,
                    scope,
                    "order-currency",
                    "order[currency_code]",
                    "Currency",
                )
                .await?;
        }
        let writable: Vec<i64> = self
            .companies
            .iter()
            .filter(|company| company.id > 0 && !company.archived)
            .map(|company| company.id)
            .collect();
        if !self.form.contains_key("order[company_id]") {
            let selected = pick_company(
                self.company_query.is_some(),
                self.company_query.as_deref().unwrap_or(""),
                scope.current_company().map(|id| id.get()),
                &writable,
            );
            if let Some(company) = selected {
                self.form
                    .insert("order[company_id]".into(), company.to_string());
            }
        }
        let company_id = self
            .form
            .get("order[company_id]")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| writable.contains(id))
            .unwrap_or(0);
        let next = if company_id > 0 {
            let p = &self.core.purchasing;
            self.suppliers = or_empty(p.list_suppliers(db, scope, company_id, true).await)?;
            self.taxes = or_empty(p.list_tax_codes(db, scope, company_id, true).await)?;
            let supplier_id = self
                .form
                .get("order[supplier_id]")
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|id| *id > 0 && self.suppliers.iter().any(|supplier| supplier.id == *id));
            self.agreements = match supplier_id {
                Some(supplier) => or_empty(
                    p.list_price_agreements(
                        db,
                        scope,
                        company_id,
                        Some(supplier),
                        crate::MAX_LIMIT,
                    )
                    .await,
                )?
                .into_iter()
                .filter(|agreement| agreement.active)
                .collect(),
                None => Vec::new(),
            };
            suggest(db, scope, &self.suppliers, company_id, supplier_id).await?
        } else {
            self.suppliers.clear();
            self.taxes.clear();
            self.agreements.clear();
            CurrencyFill::default()
        };
        apply_form(
            &mut self.form,
            "order[currency_code]",
            &mut self.currency_fill,
            next,
        );
        let supplier_id = self
            .form
            .get("order[supplier_id]")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0 && self.suppliers.iter().any(|supplier| supplier.id == *id))
            .unwrap_or(0);
        self.item_fills
            .prepare(
                db,
                scope,
                FillTarget {
                    company_id,
                    supplier_id,
                },
                &self.lines,
                &self.form,
                "order[currency_code]",
            )
            .await?;
        let today = self.today.to_string();
        self.item_fills.apply(
            &mut self.form,
            &self.lines,
            "order[currency_code]",
            &self.currency_fill.suggested,
            &today,
            &self.agreements,
        );
        Ok(())
    }
}
