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
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// A saved draft already has its lines. Remember them so the first fill
    /// does not treat that text as a new choice and replace the currency.
    pub(super) fn keep_saved(
        &mut self,
        editor: &LineEditor,
        form: &HashMap<String, String>,
        supplier_id: i64,
    ) {
        if supplier_id <= 0 {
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
                    supplier_id,
                    description: None,
                    unit: None,
                    unit_price: None,
                },
            );
        }
    }

    /// Reloads the suggestion list when the company or supplier changes, and
    /// always loads the items currently typed so a fill works past the fifty
    /// most recent.
    pub(super) async fn prepare(
        &mut self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
        editor: &LineEditor,
        form: &HashMap<String, String>,
    ) -> Result<()> {
        if supplier_id <= 0 || company_id <= 0 {
            self.suggestions.clear();
            self.matched.clear();
            self.loaded_supplier = 0;
            self.loaded_company = 0;
            self.currency_owned = None;
            self.currency_locked = false;
            return Ok(());
        }
        let client = db.get().await?;
        if self.loaded_company != company_id || self.loaded_supplier != supplier_id {
            self.suggestions =
                usual::recent_suggestions(&**client, scope.tenant(), company_id, supplier_id)
                    .await?;
            self.loaded_company = company_id;
            self.loaded_supplier = supplier_id;
            self.currency_owned = None;
            self.currency_locked = false;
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
        if self.loaded_supplier <= 0 {
            return;
        }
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
mod tests {
    use super::super::line_editor::{LineField, LineKind};
    use super::*;
    use crate::PriceAgreement;
    use std::time::SystemTime;

    static NO_FIELDS: &[LineField] = &[];
    static KIND: LineKind = LineKind {
        form: "order",
        noun: "purchase order",
        fields: NO_FIELDS,
        add_event: "add",
        remove_event: "remove",
        paste_event: "paste",
    };

    fn recent(
        item: &str,
        description: &str,
        unit: &str,
        price: &str,
        currency: &str,
    ) -> RecentItem {
        RecentItem {
            item_ref: item.into(),
            description: description.into(),
            unit: unit.into(),
            unit_price: Decimal::from_str_exact(price).unwrap(),
            currency_code: currency.into(),
        }
    }

    fn editor(item: &str) -> (LineEditor, HashMap<String, String>) {
        let mut editor = LineEditor::new(&KIND);
        let mut form = HashMap::new();
        editor.load(&mut form, 1, |_, put| {
            put("external_item_ref", item.into());
        });
        (editor, form)
    }

    fn fills(item: RecentItem) -> ItemFills {
        ItemFills {
            loaded_supplier: 7,
            loaded_company: 3,
            matched: vec![item],
            ..ItemFills::default()
        }
    }

    fn run(
        fills: &mut ItemFills,
        form: &mut HashMap<String, String>,
        editor: &LineEditor,
        suggestion: &str,
        agreements: &[PriceAgreement],
    ) {
        fills.apply(
            form,
            editor,
            "order[currency_code]",
            suggestion,
            "2026-06-01",
            agreements,
        );
    }

    fn field<'a>(form: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
        form.get(key).map(String::as_str)
    }

    #[test]
    fn choosing_an_item_fills_the_empty_line_and_currency() {
        let (editor, mut form) = editor("BOLT");
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        let row = editor.rows()[0];
        assert_eq!(
            field(&form, &editor.name(row, "description")),
            Some("Hex bolt")
        );
        assert_eq!(field(&form, &editor.name(row, "unit")), Some("kg"));
        assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("6.5"));
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
    }

    #[test]
    fn a_typed_description_stays_until_the_item_changes() {
        let (editor, mut form) = editor("BOLT");
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        form.insert("order[currency_code]".into(), "USD".into());
        run(&mut fills, &mut form, &editor, "USD", &[]);
        let row = editor.rows()[0];
        form.insert(editor.name(row, "description"), "Custom bolt".into());
        run(&mut fills, &mut form, &editor, "USD", &[]);
        assert_eq!(
            field(&form, &editor.name(row, "description")),
            Some("Custom bolt")
        );
        form.insert(editor.name(row, "external_item_ref"), "NUT".into());
        fills.matched = vec![recent("NUT", "Hex nut", "each", "1", "USD")];
        run(&mut fills, &mut form, &editor, "USD", &[]);
        assert_eq!(
            field(&form, &editor.name(row, "description")),
            Some("Hex nut")
        );
    }

    #[test]
    fn a_saved_line_keeps_its_text_and_currency() {
        let (editor, mut form) = editor("BOLT");
        let row = editor.rows()[0];
        form.insert(editor.name(row, "description"), "Special bolt".into());
        form.insert(editor.name(row, "unit"), "box".into());
        form.insert(editor.name(row, "unit_price"), "8".into());
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        fills.keep_saved(&editor, &form, 7);
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(
            field(&form, &editor.name(row, "description")),
            Some("Special bolt")
        );
        assert_eq!(field(&form, &editor.name(row, "unit")), Some("box"));
        assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("8"));
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
    }

    #[test]
    fn a_locked_currency_does_not_take_another_currency_price() {
        let (editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        run(&mut fills, &mut form, &editor, "USD", &[]);
        let row = editor.rows()[0];
        assert_eq!(
            field(&form, &editor.name(row, "description")),
            Some("Hex bolt")
        );
        assert_eq!(field(&form, &editor.name(row, "unit_price")), None);
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
    }

    #[test]
    fn an_owned_price_follows_the_quantity_tier() {
        let (editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "USD".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "9", "USD"));
        let tiers = [
            PriceAgreement {
                id: 1,
                min_quantity: Decimal::ZERO,
                unit_price: Decimal::from(5),
                ..shelf_copy()
            },
            PriceAgreement {
                id: 2,
                min_quantity: Decimal::from(10),
                unit_price: Decimal::from(4),
                ..shelf_copy()
            },
        ];
        run(&mut fills, &mut form, &editor, "USD", &tiers);
        let row = editor.rows()[0];
        assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("5"));
        form.insert(editor.name(row, "quantity"), "10".into());
        run(&mut fills, &mut form, &editor, "USD", &tiers);
        assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("4"));
    }

    #[test]
    fn a_custom_line_price_locks_the_order_currency() {
        let mut editor = LineEditor::new(&KIND);
        let mut form = HashMap::new();
        editor.load(&mut form, 2, |index, put| {
            if index == 0 {
                put("description", "Custom fabrication".into());
                put("unit_price", "500".into());
            } else {
                put("external_item_ref", "BOLT".into());
            }
        });
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        let second = editor.rows()[1];
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
        assert_eq!(
            field(&form, &editor.name(second, "description")),
            Some("Hex bolt")
        );
        assert_eq!(field(&form, &editor.name(second, "unit_price")), None);
    }

    #[test]
    fn entering_a_qualifying_quantity_after_the_item_fills_tier_currency_and_price() {
        let (editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = ItemFills {
            loaded_supplier: 7,
            loaded_company: 3,
            ..ItemFills::default()
        };
        let tier = [PriceAgreement {
            id: 2,
            min_quantity: Decimal::from(10),
            unit_price: Decimal::from(4),
            ..shelf_copy()
        }];
        run(&mut fills, &mut form, &editor, "EUR", &tier);
        let row = editor.rows()[0];
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
        assert_eq!(field(&form, &editor.name(row, "unit_price")), None);
        form.insert(editor.name(row, "quantity"), "10".into());
        run(&mut fills, &mut form, &editor, "EUR", &tier);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("4"));
    }

    #[test]
    fn a_second_item_in_another_currency_keeps_the_order_currency_and_first_price() {
        let (mut editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = ItemFills {
            loaded_supplier: 7,
            loaded_company: 3,
            matched: vec![
                recent("BOLT", "Hex bolt", "kg", "5", "USD"),
                recent("NUT", "Hex nut", "kg", "10", "GBP"),
            ],
            ..ItemFills::default()
        };
        let first = editor.rows()[0];
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("5"));

        editor.add().unwrap();
        let second = editor.rows()[1];
        form.insert(editor.name(second, "external_item_ref"), "NUT".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("5"));
        assert_eq!(
            field(&form, &editor.name(second, "description")),
            Some("Hex nut")
        );
        assert_eq!(field(&form, &editor.name(second, "unit_price")), None);

        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("5"));
        assert_eq!(field(&form, &editor.name(second, "unit_price")), None);
    }

    #[test]
    fn reverting_currency_to_the_suggestion_keeps_the_buyers_choice() {
        let (mut editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = ItemFills {
            loaded_supplier: 7,
            loaded_company: 3,
            matched: vec![
                recent("BOLT", "Hex bolt", "kg", "5", "USD"),
                recent("NUT", "Hex nut", "kg", "10", "USD"),
            ],
            ..ItemFills::default()
        };
        let first = editor.rows()[0];
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("5"));

        form.insert("order[currency_code]".into(), "EUR".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some(""));

        form.insert(editor.name(first, "quantity"), "10".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some(""));

        editor.add().unwrap();
        let second = editor.rows()[1];
        form.insert(editor.name(second, "external_item_ref"), "NUT".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
        assert_eq!(field(&form, &editor.name(second, "unit_price")), None);

        form.insert("order[currency_code]".into(), String::new());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("5"));
    }

    #[test]
    fn switching_from_a_manual_currency_back_to_the_suggestion_stays_locked() {
        let (editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "GBP".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "5", "USD"));
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));

        form.insert("order[currency_code]".into(), "EUR".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        let first = editor.rows()[0];
        assert_eq!(field(&form, "order[currency_code]"), Some("EUR"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), None);
    }

    #[test]
    fn switching_the_only_auto_filled_line_updates_currency_until_another_is_priced() {
        let (mut editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = ItemFills {
            loaded_supplier: 7,
            loaded_company: 3,
            matched: vec![
                recent("BOLT", "Hex bolt", "kg", "5", "USD"),
                recent("NUT", "Hex nut", "kg", "10", "GBP"),
                recent("WASHER", "Flat washer", "kg", "2", "GBP"),
            ],
            ..ItemFills::default()
        };
        let first = editor.rows()[0];
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));

        form.insert(editor.name(first, "external_item_ref"), "NUT".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("10"));

        editor.add().unwrap();
        let second = editor.rows()[1];
        form.insert(editor.name(second, "external_item_ref"), "WASHER".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, &editor.name(second, "unit_price")), Some("2"));

        form.insert(editor.name(first, "external_item_ref"), "BOLT".into());
        run(&mut fills, &mut form, &editor, "EUR", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
        assert_eq!(field(&form, &editor.name(second, "unit_price")), Some("2"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some(""));
    }

    #[test]
    fn a_blank_currency_with_a_priced_line_does_not_fill_foreign_prices() {
        let mut editor = LineEditor::new(&KIND);
        let mut form = HashMap::new();
        editor.load(&mut form, 3, |index, put| match index {
            0 => {
                put("description", "Custom fabrication".into());
                put("unit_price", "500".into());
            }
            1 => put("external_item_ref", "BOLT".into()),
            _ => put("external_item_ref", "NUT".into()),
        });
        let mut fills = ItemFills {
            loaded_supplier: 7,
            loaded_company: 3,
            matched: vec![
                recent("BOLT", "Hex bolt", "kg", "5", "USD"),
                recent("NUT", "Hex nut", "each", "10", "GBP"),
            ],
            ..ItemFills::default()
        };
        run(&mut fills, &mut form, &editor, "", &[]);
        let first = editor.rows()[0];
        let second = editor.rows()[1];
        let third = editor.rows()[2];
        assert_eq!(field(&form, "order[currency_code]"), None);
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("500"));
        assert_eq!(
            field(&form, &editor.name(second, "description")),
            Some("Hex bolt")
        );
        assert_eq!(field(&form, &editor.name(second, "unit")), Some("kg"));
        assert_eq!(field(&form, &editor.name(second, "unit_price")), None);
        assert_eq!(
            field(&form, &editor.name(third, "description")),
            Some("Hex nut")
        );
        assert_eq!(field(&form, &editor.name(third, "unit")), Some("each"));
        assert_eq!(field(&form, &editor.name(third, "unit_price")), None);

        form.insert("order[currency_code]".into(), "USD".into());
        run(&mut fills, &mut form, &editor, "", &[]);
        assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
        assert_eq!(field(&form, &editor.name(first, "unit_price")), Some("500"));
        assert_eq!(field(&form, &editor.name(second, "unit_price")), Some("5"));
        assert_eq!(field(&form, &editor.name(third, "unit_price")), None);
    }

    fn shelf_copy() -> PriceAgreement {
        PriceAgreement {
            id: 0,
            supplier_id: 7,
            external_item_ref: "BOLT".into(),
            currency_code: "USD".into(),
            min_quantity: Decimal::ZERO,
            max_quantity: None,
            unit_price: Decimal::ZERO,
            effective_on: "2026-01-01".into(),
            effective_until: None,
            active: true,
            inserted_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            company_id: 3,
        }
    }
}
