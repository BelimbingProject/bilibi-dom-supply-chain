//! The new purchase order form's company: its suppliers, tax codes, currency
//! and the item fill that follows them.
use super::super::item_fill::FillTarget;
use super::super::order_currency::{apply_form, suggest, CurrencyFill};
use super::super::pick_company;
use super::Orders;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;

/// What the form's supplier, tax code and price agreement lists were loaded
/// for, with a fingerprint of their rows. A form event that keeps the same
/// company and supplier, with unchanged rows and no requested reload, keeps
/// the lists instead of reading them again.
#[derive(Clone, Debug)]
pub(super) struct FormLoaded {
    company_id: i64,
    supplier_id: i64,
    fingerprint: String,
}

impl Orders {
    /// Suppliers and tax codes follow the company chosen on the draft, not the
    /// list filter. Archived companies are not writable.
    pub(super) async fn load_form_company(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        reload: bool,
    ) -> Result<()> {
        if !self.can_manage || !self.creating {
            self.suppliers.clear();
            self.taxes.clear();
            self.agreements.clear();
            self.form_loaded = None;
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
        let today = self.today.to_string();
        if company_id == 0 {
            self.suppliers.clear();
            self.taxes.clear();
            self.agreements.clear();
            self.form_loaded = Some(FormLoaded {
                company_id: 0,
                supplier_id: 0,
                fingerprint: String::new(),
            });
            return self.apply_form_fills(db, scope, 0, 0, &today).await;
        }
        let raw_supplier = self
            .form
            .get("order[supplier_id]")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0)
            .unwrap_or(0);
        let mut checked = None;
        if !reload {
            if let Some(loaded) = self
                .form_loaded
                .as_ref()
                .filter(|loaded| loaded.company_id == company_id)
            {
                let authorized = {
                    let client = db.get().await?;
                    match crate::authorize(&**client, scope, company_id, crate::VIEW).await {
                        Ok(()) => true,
                        Err(Error::Forbidden | Error::NotFound) => false,
                        Err(error) => return Err(error),
                    }
                };
                if !authorized {
                    self.suppliers.clear();
                    self.taxes.clear();
                    self.agreements.clear();
                    self.form_loaded = None;
                    return self
                        .apply_form_fills(db, scope, company_id, 0, &today)
                        .await;
                }
                let fingerprint = self
                    .fingerprint(db, scope, company_id, raw_supplier)
                    .await?;
                if loaded.supplier_id == raw_supplier && loaded.fingerprint == fingerprint {
                    return self
                        .apply_form_fills(db, scope, company_id, raw_supplier, &today)
                        .await;
                }
                checked = Some(fingerprint);
            }
        }
        // The fingerprint is taken before any list is read, so a write that
        // lands while the lists load can only make the next load reload again.
        let fingerprint = match checked {
            Some(fingerprint) => fingerprint,
            None => {
                self.fingerprint(db, scope, company_id, raw_supplier)
                    .await?
            }
        };
        self.form_loaded = None;
        let p = &self.core.purchasing;
        let denied = |error: &Error| matches!(error, Error::Forbidden | Error::NotFound);
        let suppliers = match p.list_suppliers(db, scope, company_id, true).await {
            Ok(rows) => rows,
            Err(error) if denied(&error) => {
                return self.without_view(db, scope, company_id, &today).await;
            }
            Err(error) => return Err(error),
        };
        let taxes = match p.list_tax_codes(db, scope, company_id, true).await {
            Ok(rows) => rows,
            Err(error) if denied(&error) => {
                return self.without_view(db, scope, company_id, &today).await;
            }
            Err(error) => return Err(error),
        };
        self.suppliers = suppliers;
        self.taxes = taxes;
        let supplier_id = (raw_supplier > 0)
            .then_some(raw_supplier)
            .filter(|id| self.suppliers.iter().any(|supplier| supplier.id == *id))
            .unwrap_or(0);
        self.agreements = match (supplier_id > 0).then_some(supplier_id) {
            Some(supplier) => match p
                .list_price_agreements(db, scope, company_id, Some(supplier), crate::MAX_LIMIT)
                .await
            {
                Ok(rows) => rows
                    .into_iter()
                    .filter(|agreement| agreement.active)
                    .collect(),
                Err(error) if denied(&error) => {
                    return self.without_view(db, scope, company_id, &today).await;
                }
                Err(error) => return Err(error),
            },
            None => Vec::new(),
        };
        self.apply_form_fills(db, scope, company_id, supplier_id, &today)
            .await?;
        // A requested supplier no longer in the company's list leaves nothing
        // to compare a stored choice against; the next event reads again.
        if raw_supplier > 0 && supplier_id == 0 {
            self.form_loaded = None;
        } else {
            self.form_loaded = Some(FormLoaded {
                company_id,
                supplier_id,
                fingerprint,
            });
        }
        Ok(())
    }

    async fn fingerprint(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
    ) -> Result<String> {
        let client = db.get().await?;
        crate::form_choices::fingerprint(&**client, scope.tenant(), company_id, supplier_id).await
    }

    async fn without_view(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        today: &str,
    ) -> Result<()> {
        self.suppliers.clear();
        self.taxes.clear();
        self.agreements.clear();
        self.form_loaded = None;
        self.apply_form_fills(db, scope, company_id, 0, today).await
    }

    async fn apply_form_fills(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
        today: &str,
    ) -> Result<()> {
        let next = if company_id > 0 {
            suggest(
                db,
                scope,
                &self.suppliers,
                company_id,
                (supplier_id > 0).then_some(supplier_id),
            )
            .await?
        } else {
            CurrencyFill::default()
        };
        apply_form(
            &mut self.form,
            "order[currency_code]",
            &mut self.currency_fill,
            next,
        );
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
        self.item_fills.apply(
            &mut self.form,
            &self.lines,
            "order[currency_code]",
            &self.currency_fill.suggested,
            today,
            &self.agreements,
        );
        Ok(())
    }
}
