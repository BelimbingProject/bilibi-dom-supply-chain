//! Filling a purchase-order line from the item the buyer chose.
//!
//! An empty description, unit and unit price take the supplier's usual values.
//! A value this fill wrote is replaced when the item or the supplier changes,
//! and cleared when the new item has nothing for that field. A value the buyer
//! typed stays until that change. The order currency changes only while it is
//! empty, still the supplier or company suggestion, or a currency this fill
//! wrote, and only when nobody has typed a unit price.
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
            return Ok(());
        }
        let client = db.get().await?;
        if self.loaded_company != company_id || self.loaded_supplier != supplier_id {
            self.suggestions =
                usual::recent_suggestions(&**client, scope.tenant(), company_id, supplier_id)
                    .await?;
            self.loaded_company = company_id;
            self.loaded_supplier = supplier_id;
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
            .is_some_and(|owned| owned == &current_currency);
        let may_replace_currency = current_currency.is_empty()
            || (!suggestion.is_empty() && current_currency.eq_ignore_ascii_case(suggestion))
            || currency_still_ours;
        if !may_replace_currency {
            self.currency_owned = None;
        }

        struct Plan {
            row: u32,
            item_ref: String,
            switched: bool,
            /// First time this row has an item, including the buyer's first choice.
            fresh: bool,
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
            let (switched, fresh, owned_description, owned_unit, owned_price) =
                match self.rows.get(&row) {
                    None => (false, true, None, None, None),
                    Some(owned) => (
                        usual::item_key(&owned.item_ref) != usual::item_key(&item_ref)
                            || owned.supplier_id != supplier_id,
                        false,
                        owned.description.clone(),
                        owned.unit.clone(),
                        owned.unit_price.clone(),
                    ),
                };
            plans.push(Plan {
                row,
                item_ref,
                switched,
                fresh,
                owned_description,
                owned_unit,
                owned_price,
            });
        }

        let typed_price = present.iter().any(|&row| {
            let price = editor.value(form, row, "unit_price");
            if price.trim().is_empty() {
                return false;
            }
            let owned = plans
                .iter()
                .find(|plan| plan.row == row)
                .and_then(|plan| plan.owned_price.as_deref());
            owned != Some(price.as_str())
        });
        let any_priced = present
            .iter()
            .any(|&row| !editor.value(form, row, "unit_price").trim().is_empty());
        let seek_currency = current_currency.is_empty()
            || !any_priced
            || plans.iter().any(|plan| plan.switched || plan.fresh);
        let mut pricing_currency = current_currency.clone();
        let mut currency_from_item = false;
        if may_replace_currency && !typed_price && seek_currency {
            for plan in &plans {
                if !(current_currency.is_empty() || !any_priced || plan.switched || plan.fresh) {
                    continue;
                }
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
                        break;
                    }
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
        let allow_other = pricing_currency.is_empty();
        for plan in plans {
            let usual = usual::usual_item(
                &plan.item_ref,
                parse_qty(&editor.value(form, plan.row, "quantity")),
                preferred,
                allow_other,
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

    #[test]
    fn choosing_an_item_fills_the_empty_line_and_currency() {
        let (editor, mut form) = editor("BOLT");
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[],
        );
        let row = editor.rows()[0];
        assert_eq!(
            form.get(&editor.name(row, "description"))
                .map(String::as_str),
            Some("Hex bolt")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit")).map(String::as_str),
            Some("kg")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            Some("6.5")
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("USD")
        );
    }

    #[test]
    fn a_typed_description_stays_until_the_item_changes() {
        let (editor, mut form) = editor("BOLT");
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        form.insert("order[currency_code]".into(), "USD".into());
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "USD",
            "2026-06-01",
            &[],
        );
        let row = editor.rows()[0];
        form.insert(editor.name(row, "description"), "Custom bolt".into());
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "USD",
            "2026-06-01",
            &[],
        );
        assert_eq!(
            form.get(&editor.name(row, "description"))
                .map(String::as_str),
            Some("Custom bolt")
        );
        form.insert(editor.name(row, "external_item_ref"), "NUT".into());
        fills.matched = vec![recent("NUT", "Hex nut", "each", "1", "USD")];
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "USD",
            "2026-06-01",
            &[],
        );
        assert_eq!(
            form.get(&editor.name(row, "description"))
                .map(String::as_str),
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
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[],
        );
        assert_eq!(
            form.get(&editor.name(row, "description"))
                .map(String::as_str),
            Some("Special bolt")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit")).map(String::as_str),
            Some("box")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            Some("8")
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("EUR")
        );
    }

    #[test]
    fn a_locked_currency_does_not_take_another_currency_price() {
        let (editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "EUR".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "6.50", "USD"));
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "USD",
            "2026-06-01",
            &[],
        );
        let row = editor.rows()[0];
        assert_eq!(
            form.get(&editor.name(row, "description"))
                .map(String::as_str),
            Some("Hex bolt")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            None
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("EUR")
        );
    }

    #[test]
    fn an_owned_price_follows_the_quantity_tier() {
        let (editor, mut form) = editor("BOLT");
        form.insert("order[currency_code]".into(), "USD".into());
        let mut fills = fills(recent("BOLT", "Hex bolt", "kg", "9", "USD"));
        let shelf = PriceAgreement {
            id: 1,
            supplier_id: 7,
            external_item_ref: "BOLT".into(),
            currency_code: "USD".into(),
            min_quantity: Decimal::ZERO,
            max_quantity: None,
            unit_price: Decimal::from(5),
            effective_on: "2026-01-01".into(),
            effective_until: None,
            active: true,
            inserted_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            company_id: 3,
        };
        let mut tier = shelf.clone();
        tier.id = 2;
        tier.min_quantity = Decimal::from(10);
        tier.unit_price = Decimal::from(4);
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "USD",
            "2026-06-01",
            &[shelf, tier],
        );
        let row = editor.rows()[0];
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            Some("5")
        );
        form.insert(editor.name(row, "quantity"), "10".into());
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "USD",
            "2026-06-01",
            &[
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
            ],
        );
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            Some("4")
        );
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
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[],
        );
        let second = editor.rows()[1];
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("EUR")
        );
        assert_eq!(
            form.get(&editor.name(second, "description"))
                .map(String::as_str),
            Some("Hex bolt")
        );
        assert_eq!(
            form.get(&editor.name(second, "unit_price"))
                .map(String::as_str),
            None
        );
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
        let tier = PriceAgreement {
            id: 2,
            min_quantity: Decimal::from(10),
            unit_price: Decimal::from(4),
            ..shelf_copy()
        };
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            std::slice::from_ref(&tier),
        );
        let row = editor.rows()[0];
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("EUR")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            None
        );
        form.insert(editor.name(row, "quantity"), "10".into());
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[tier],
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("USD")
        );
        assert_eq!(
            form.get(&editor.name(row, "unit_price"))
                .map(String::as_str),
            Some("4")
        );
    }

    #[test]
    fn two_items_in_different_currencies_do_not_oscillate_on_refresh() {
        let mut editor = LineEditor::new(&KIND);
        let mut form = HashMap::new();
        editor.load(&mut form, 1, |_, put| {
            put("external_item_ref", "BOLT".into());
        });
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
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[],
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("USD")
        );
        editor.add().unwrap();
        let second = editor.rows()[1];
        form.insert(editor.name(second, "external_item_ref"), "NUT".into());
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[],
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("GBP")
        );
        fills.apply(
            &mut form,
            &editor,
            "order[currency_code]",
            "EUR",
            "2026-06-01",
            &[],
        );
        assert_eq!(
            form.get("order[currency_code]").map(String::as_str),
            Some("GBP")
        );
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
