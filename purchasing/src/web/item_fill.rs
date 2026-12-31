//! Filling a purchase-order line from the item the buyer chose.
//!
//! An empty description, unit and unit price take the supplier's usual values.
//! A value this fill wrote is replaced when the item or the supplier changes,
//! and cleared when the new item has nothing for that field. A value the buyer
//! typed stays until that change. The order currency changes only while it is
//! empty, still the unedited supplier or company suggestion, or a currency this
//! fill wrote, and only while no kept line already has a unit price.
use super::line_editor::LineEditor;
use crate::usual::{self, RecentItem, UsualItem};
use crate::PriceAgreement;
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Default)]
struct Owned {
    item_ref: String,
    company_id: i64,
    supplier_id: i64,
    description: Option<String>,
    unit: Option<String>,
    unit_price: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ItemFills {
    rows: HashMap<u32, Owned>,
    suggestions: Vec<RecentItem>,
    matched: Vec<RecentItem>,
    loaded_supplier: i64,
    loaded_company: i64,
    currency_owned: Option<String>,
    currency_locked: bool,
}

impl ItemFills {
    /// A saved draft already has its lines. Remember them so the first fill
    /// does not treat that text as a new choice and replace the currency.
    pub(super) fn keep_saved(
        &mut self,
        editor: &LineEditor,
        form: &HashMap<String, String>,
        company_id: i64,
        supplier_id: i64,
    ) {
        if company_id <= 0 || supplier_id <= 0 {
            return;
        }
        for &row in editor.rows() {
            if self.rows.contains_key(&row) {
                continue;
            }
            let item_ref = editor
                .value(form, row, "external_item_ref")
                .trim()
                .to_owned();
            if item_ref.is_empty() {
                continue;
            }
            self.rows.insert(
                row,
                Owned {
                    item_ref,
                    company_id,
                    supplier_id,
                    description: None,
                    unit: None,
                    unit_price: None,
                },
            );
        }
    }

    fn reset_currency_for_change(&mut self, form: &HashMap<String, String>, currency_key: &str) {
        let current = form.get(currency_key).map_or("", |value| value.trim());
        let still_ours = !current.is_empty()
            && self
                .currency_owned
                .as_ref()
                .is_some_and(|owned| owned.eq_ignore_ascii_case(current));
        if !still_ours {
            self.currency_owned = None;
        }
        self.currency_locked = false;
    }

    fn clear_target(&mut self, form: &HashMap<String, String>, currency_key: &str) {
        self.suggestions.clear();
        self.matched.clear();
        self.loaded_supplier = 0;
        self.loaded_company = 0;
        self.reset_currency_for_change(form, currency_key);
    }

    fn finish_target(
        &mut self,
        company_id: i64,
        supplier_id: i64,
        suggestions: Vec<RecentItem>,
        form: &HashMap<String, String>,
        currency_key: &str,
    ) {
        self.suggestions = suggestions;
        self.loaded_company = company_id;
        self.loaded_supplier = supplier_id;
        self.reset_currency_for_change(form, currency_key);
    }

    /// Reloads the suggestion list when the company or supplier changes, and
    /// always loads the items currently typed so a fill works past the fifty
    /// most recent.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare(
        &mut self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
        editor: &LineEditor,
        form: &HashMap<String, String>,
        currency_key: &str,
    ) -> Result<()> {
        if supplier_id <= 0 || company_id <= 0 {
            self.clear_target(form, currency_key);
            return Ok(());
        }
        let client = db.get().await?;
        if self.loaded_company != company_id || self.loaded_supplier != supplier_id {
            let suggestions =
                usual::recent_suggestions(&**client, scope.tenant(), company_id, supplier_id)
                    .await?;
            self.finish_target(company_id, supplier_id, suggestions, form, currency_key);
        }
        let refs: Vec<String> = editor
            .rows()
            .iter()
            .map(|&row| editor.value(form, row, "external_item_ref"))
            .filter(|item| !item.trim().is_empty())
            .collect();
        self.matched = if refs.is_empty() {
            Vec::new()
        } else {
            usual::items_named(&**client, scope.tenant(), company_id, supplier_id, &refs).await?
        };
        Ok(())
    }

    /// Item references for the datalist: current agreements in any currency,
    /// then earlier items. An agreement's stored casing wins.
    pub(super) fn suggestions(&self, agreements: &[PriceAgreement], today: &str) -> Vec<String> {
        let mut items = BTreeMap::new();
        for agreement in agreements {
            if !usual::agreement_live(agreement, today) {
                continue;
            }
            items
                .entry(usual::item_key(&agreement.external_item_ref))
                .or_insert_with(|| agreement.external_item_ref.clone());
        }
        for recent in &self.suggestions {
            items
                .entry(usual::item_key(&recent.item_ref))
                .or_insert_with(|| recent.item_ref.clone());
        }
        items.into_values().collect()
    }

    pub(super) fn apply(
        &mut self,
        form: &mut HashMap<String, String>,
        editor: &LineEditor,
        currency_key: &str,
        supplier_currency: &str,
        today: &str,
        agreements: &[PriceAgreement],
    ) {
        if self.loaded_supplier <= 0 || self.loaded_company <= 0 {
            return;
        }
        let company_id = self.loaded_company;
        let supplier_id = self.loaded_supplier;
        let present: Vec<u32> = editor.rows().to_vec();
        self.rows.retain(|row, _| present.contains(row));
        let current_currency = form
            .get(currency_key)
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
        let suggestion = supplier_currency.trim();
        let currency_still_ours = self
            .currency_owned
            .as_ref()
            .is_some_and(|owned| owned.eq_ignore_ascii_case(&current_currency));
        if current_currency.is_empty() {
            self.currency_owned = None;
            self.currency_locked = false;
        } else if self.currency_owned.is_some() && !currency_still_ours {
            self.currency_owned = None;
            self.currency_locked = true;
        } else if !currency_still_ours
            && (suggestion.is_empty() || !current_currency.eq_ignore_ascii_case(suggestion))
        {
            self.currency_locked = true;
        }
        let may_replace_currency = !self.currency_locked;

        struct Plan {
            row: u32,
            item_ref: String,
            switched: bool,
            owned_description: Option<String>,
            owned_unit: Option<String>,
            owned_price: Option<String>,
        }
        let mut plans = Vec::new();
        for &row in &present {
            let item_ref = editor
                .value(form, row, "external_item_ref")
                .trim()
                .to_owned();
            if item_ref.is_empty() {
                self.rows.remove(&row);
                continue;
            }
            let (switched, owned_description, owned_unit, owned_price) = match self.rows.get(&row) {
                None => (false, None, None, None),
                Some(owned) => (
                    usual::item_key(&owned.item_ref) != usual::item_key(&item_ref)
                        || owned.company_id != company_id
                        || owned.supplier_id != supplier_id,
                    owned.description.clone(),
                    owned.unit.clone(),
                    owned.unit_price.clone(),
                ),
            };
            plans.push(Plan {
                row,
                item_ref,
                switched,
                owned_description,
                owned_unit,
                owned_price,
            });
        }

        let has_price = present.iter().any(|&row| {
            let price = editor.value(form, row, "unit_price");
            if price.trim().is_empty() {
                return false;
            }
            let replaceable = plans
                .iter()
                .find(|plan| plan.row == row)
                .is_some_and(|plan| {
                    plan.switched && plan.owned_price.as_deref() == Some(price.as_str())
                });
            !replaceable
        });
        let mut pricing_currency = current_currency.clone();
        let mut currency_from_item = false;
        if may_replace_currency && !has_price {
            for plan in &plans {
                let preferred = if current_currency.is_empty() {
                    None
                } else {
                    Some(current_currency.as_str())
                };
                let usual = usual::usual_item(
                    &plan.item_ref,
                    parse_qty(&editor.value(form, plan.row, "quantity")),
                    preferred,
                    true,
                    today,
                    agreements,
                    &self.matched,
                );
                if let Some(code) = usual.and_then(|item| item.currency_code) {
                    if current_currency.is_empty() || !code.eq_ignore_ascii_case(&current_currency)
                    {
                        pricing_currency = code;
                        currency_from_item = true;
                    }
                    break;
                }
            }
        }
        if currency_from_item {
            form.insert(currency_key.to_owned(), pricing_currency.clone());
            self.currency_owned = Some(pricing_currency.clone());
        }

        let preferred = if pricing_currency.is_empty() {
            None
        } else {
            Some(pricing_currency.as_str())
        };
        for plan in plans {
            let usual = usual::usual_item(
                &plan.item_ref,
                parse_qty(&editor.value(form, plan.row, "quantity")),
                preferred,
                false,
                today,
                agreements,
                &self.matched,
            );
            let description = take_field(
                form,
                &editor.name(plan.row, "description"),
                plan.owned_description.as_deref(),
                plan.switched,
                usual
                    .as_ref()
                    .map(|item| item.description.as_str())
                    .unwrap_or(""),
            );
            let unit = take_field(
                form,
                &editor.name(plan.row, "unit"),
                plan.owned_unit.as_deref(),
                plan.switched,
                usual.as_ref().map(|item| item.unit.as_str()).unwrap_or(""),
            );
            let price = take_field(
                form,
                &editor.name(plan.row, "unit_price"),
                plan.owned_price.as_deref(),
                plan.switched,
                &price_text(usual.as_ref()),
            );
            self.rows.insert(
                plan.row,
                Owned {
                    item_ref: plan.item_ref,
                    company_id,
                    supplier_id,
                    description,
                    unit,
                    unit_price: price,
                },
            );
        }
    }
}

fn parse_qty(raw: &str) -> Option<Decimal> {
    Decimal::from_str_exact(raw.trim())
        .ok()
        .filter(|quantity| *quantity > Decimal::ZERO)
}

fn price_text(usual: Option<&UsualItem>) -> String {
    usual
        .and_then(|item| item.unit_price)
        .map(|price| price.normalize().to_string())
        .unwrap_or_default()
}

/// `Some` is the text this fill now owns. `None` means the buyer owns the field.
fn take_field(
    form: &mut HashMap<String, String>,
    key: &str,
    owned: Option<&str>,
    switched: bool,
    next: &str,
) -> Option<String> {
    let current = form.get(key).cloned().unwrap_or_default();
    let still_ours = owned.is_some_and(|value| current == value);
    let next = next.trim();
    let replace = current.trim().is_empty() || still_ours || (switched && !next.is_empty());
    if !replace {
        return None;
    }
    if !next.is_empty() {
        form.insert(key.to_owned(), next.to_owned());
        return Some(next.to_owned());
    }
    if still_ours {
        form.insert(key.to_owned(), String::new());
    }
    None
}

#[cfg(test)]
mod tests;
