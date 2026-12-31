//! Whether the item fill may replace the order's currency box.
//!
//! The fill may replace the currency while the box is empty, still holds the
//! supplier or company suggestion, or still holds a currency this fill wrote.
//! Once the buyer moves the box away from a filled currency or types a manual
//! currency, it stays locked until the buyer clears the box or switches
//! supplier or company.

#[derive(Clone, Debug, Default)]
pub(super) struct CurrencyGate {
    owned: Option<String>,
    locked: bool,
}

impl CurrencyGate {
    /// Unlocks the currency for a supplier or company change, keeping ownership
    /// when the form still holds the currency this fill last wrote.
    pub(super) fn reset_for_change(&mut self, current: &str) {
        let current = current.trim();
        let still_ours = !current.is_empty()
            && self
                .owned
                .as_ref()
                .is_some_and(|owned| owned.eq_ignore_ascii_case(current));
        if !still_ours {
            self.owned = None;
        }
        self.locked = false;
    }

    /// Updates lock and ownership against the form's current currency and the
    /// supplier or company suggestion, returning whether the fill may replace it.
    pub(super) fn may_replace(&mut self, current: &str, suggestion: &str) -> bool {
        let current = current.trim();
        let suggestion = suggestion.trim();
        let still_ours = self
            .owned
            .as_ref()
            .is_some_and(|owned| owned.eq_ignore_ascii_case(current));
        if current.is_empty() {
            self.owned = None;
            self.locked = false;
        } else if self.owned.is_some() && !still_ours {
            self.owned = None;
            self.locked = true;
        } else if !still_ours
            && (suggestion.is_empty() || !current.eq_ignore_ascii_case(suggestion))
        {
            self.locked = true;
        }
        !self.locked
    }

    pub(super) fn take(&mut self, code: &str) {
        self.owned = Some(code.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::line_editor::{LineEditor, LineField, LineKind};
    use super::super::super::order_currency::{apply_form, CurrencyFill};
    use super::super::ItemFills;
    use crate::prices::usual::RecentItem;
    use rust_decimal::Decimal;
    use std::collections::HashMap;

    const CUR: &str = "order[currency_code]";
    static NO_FIELDS: &[LineField] = &[];
    static KIND: LineKind = LineKind {
        form: "order",
        noun: "purchase order",
        fields: NO_FIELDS,
        add_event: "add",
        remove_event: "remove",
        paste_event: "paste",
    };

    fn recent(item: &str, desc: &str, unit: &str, price: &str, currency: &str) -> RecentItem {
        RecentItem {
            item_ref: item.into(),
            description: desc.into(),
            unit: unit.into(),
            unit_price: Decimal::from_str_exact(price).unwrap(),
            currency_code: currency.into(),
        }
    }

    fn editor(item: &str) -> (LineEditor, HashMap<String, String>) {
        let mut ed = LineEditor::new(&KIND);
        let mut form = HashMap::new();
        ed.load(&mut form, 1, |_, put| put("external_item_ref", item.into()));
        (ed, form)
    }

    fn run(
        fills: &mut ItemFills,
        form: &mut HashMap<String, String>,
        ed: &LineEditor,
        suggestion: &str,
    ) {
        fills.apply(form, ed, CUR, suggestion, "2026-06-01", &[]);
    }

    fn suggest(
        form: &mut HashMap<String, String>,
        cf: &mut CurrencyFill,
        company_id: i64,
        supplier_id: i64,
        suggested: &str,
    ) {
        apply_form(
            form,
            CUR,
            cf,
            CurrencyFill {
                company_id,
                supplier_id,
                suggested: suggested.into(),
            },
        );
    }

    fn switch_target(
        fills: &mut ItemFills,
        company_id: i64,
        supplier_id: i64,
        matched: Vec<RecentItem>,
        form: &HashMap<String, String>,
    ) {
        if supplier_id <= 0 || company_id <= 0 {
            fills.clear_target(form, CUR);
        } else {
            fills.finish_target(company_id, supplier_id, matched.clone(), form, CUR);
            fills.matched = matched;
        }
    }

    fn cur(form: &HashMap<String, String>) -> Option<&str> {
        form.get(CUR).map(String::as_str)
    }

    fn cell<'a>(
        form: &'a HashMap<String, String>,
        ed: &LineEditor,
        row: u32,
        name: &str,
    ) -> Option<&'a str> {
        form.get(&ed.name(row, name)).map(String::as_str)
    }

    fn set(form: &mut HashMap<String, String>, ed: &LineEditor, row: u32, name: &str, val: &str) {
        form.insert(ed.name(row, name), val.into());
    }

    #[test]
    fn reverting_currency_to_the_suggestion_keeps_the_buyers_choice() {
        let (mut ed, mut form) = editor("BOLT");
        form.insert(CUR.into(), "EUR".into());
        let mut f = ItemFills::default();
        switch_target(
            &mut f,
            3,
            7,
            vec![
                recent("BOLT", "Hex bolt", "kg", "5", "USD"),
                recent("NUT", "Hex nut", "kg", "10", "USD"),
            ],
            &form,
        );
        let first = ed.rows()[0];
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("USD"));
        assert_eq!(cell(&form, &ed, first, "unit_price"), Some("5"));

        form.insert(CUR.into(), "EUR".into());
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("EUR"));
        assert_eq!(cell(&form, &ed, first, "unit_price"), Some(""));

        set(&mut form, &ed, first, "quantity", "10");
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("EUR"));
        assert_eq!(cell(&form, &ed, first, "unit_price"), Some(""));

        ed.add().unwrap();
        let second = ed.rows()[1];
        set(&mut form, &ed, second, "external_item_ref", "NUT");
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("EUR"));
        assert_eq!(cell(&form, &ed, second, "unit_price"), None);

        form.insert(CUR.into(), String::new());
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("USD"));
        assert_eq!(cell(&form, &ed, first, "unit_price"), Some("5"));
    }

    #[test]
    fn switching_from_a_manual_currency_back_to_the_suggestion_stays_locked() {
        let (ed, mut form) = editor("BOLT");
        form.insert(CUR.into(), "GBP".into());
        let mut f = ItemFills::default();
        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("GBP"));

        form.insert(CUR.into(), "EUR".into());
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("EUR"));
        assert_eq!(cell(&form, &ed, ed.rows()[0], "unit_price"), None);
    }

    #[test]
    fn changing_supplier_without_base_currency_updates_auto_filled_currency_and_price() {
        let (ed, mut form) = editor("BOLT");
        let row = ed.rows()[0];
        let mut cf = CurrencyFill::default();
        let mut f = ItemFills::default();

        suggest(&mut form, &mut cf, 3, 7, "");
        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, &cf.suggested);
        assert_eq!(cur(&form), Some("USD"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("5"));

        suggest(&mut form, &mut cf, 3, 8, "");
        switch_target(
            &mut f,
            3,
            8,
            vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
            &form,
        );
        run(&mut f, &mut form, &ed, &cf.suggested);
        assert_eq!(cur(&form), Some("GBP"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("10"));
    }

    #[test]
    fn clearing_supplier_before_picking_another_does_not_lock_auto_filled_currency() {
        let (ed, mut form) = editor("BOLT");
        let row = ed.rows()[0];
        let mut f = ItemFills::default();

        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, "");
        assert_eq!(cur(&form), Some("USD"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("5"));

        switch_target(&mut f, 3, 0, Vec::new(), &form);
        run(&mut f, &mut form, &ed, "");

        switch_target(
            &mut f,
            3,
            8,
            vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
            &form,
        );
        run(&mut f, &mut form, &ed, "");
        assert_eq!(cur(&form), Some("GBP"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("10"));
    }

    #[test]
    fn draft_edit_supplier_change_does_not_lock_previous_auto_filled_currency() {
        let (ed, mut form) = editor("BOLT");
        let row = ed.rows()[0];
        form.insert(CUR.into(), "EUR".into());
        let mut f = ItemFills::default();

        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("USD"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("5"));

        switch_target(
            &mut f,
            3,
            8,
            vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
            &form,
        );
        run(&mut f, &mut form, &ed, "EUR");
        assert_eq!(cur(&form), Some("GBP"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("10"));
    }

    #[test]
    fn changing_supplier_after_apply_form_replaces_currency_adopts_new_item_currency() {
        let (ed, mut form) = editor("BOLT");
        let row = ed.rows()[0];
        let mut cf = CurrencyFill::default();
        let mut f = ItemFills::default();

        suggest(&mut form, &mut cf, 3, 7, "EUR");
        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, &cf.suggested);
        assert_eq!(cur(&form), Some("USD"));

        suggest(&mut form, &mut cf, 3, 8, "GBP");
        assert_eq!(cur(&form), Some("GBP"));
        switch_target(
            &mut f,
            3,
            8,
            vec![recent("BOLT", "Hex bolt", "kg", "12", "JPY")],
            &form,
        );
        run(&mut f, &mut form, &ed, &cf.suggested);
        assert_eq!(cur(&form), Some("JPY"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("12"));
    }

    #[test]
    fn typing_a_currency_while_supplier_is_cleared_keeps_it_on_next_supplier() {
        let (ed, mut form) = editor("BOLT");
        let row = ed.rows()[0];
        let mut f = ItemFills::default();

        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, "");
        assert_eq!(cur(&form), Some("USD"));

        switch_target(&mut f, 3, 0, Vec::new(), &form);
        form.insert(CUR.into(), "CHF".into());
        switch_target(&mut f, 3, 0, Vec::new(), &form);

        switch_target(
            &mut f,
            3,
            8,
            vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
            &form,
        );
        run(&mut f, &mut form, &ed, "");
        assert_eq!(cur(&form), Some("CHF"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some(""));
    }

    #[test]
    fn changing_company_without_base_currency_updates_auto_filled_currency_and_price() {
        let (ed, mut form) = editor("BOLT");
        let row = ed.rows()[0];
        let mut f = ItemFills::default();

        switch_target(
            &mut f,
            3,
            7,
            vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
            &form,
        );
        run(&mut f, &mut form, &ed, "");
        assert_eq!(cur(&form), Some("USD"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("5"));

        switch_target(&mut f, 4, 0, Vec::new(), &form);
        switch_target(
            &mut f,
            4,
            9,
            vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
            &form,
        );
        run(&mut f, &mut form, &ed, "");
        assert_eq!(cur(&form), Some("GBP"));
        assert_eq!(cell(&form, &ed, row, "unit_price"), Some("10"));
    }
}
