use super::super::line_editor::{LineField, LineKind};
use super::super::order_currency::{apply_form, CurrencyFill};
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

fn recent(item: &str, description: &str, unit: &str, price: &str, currency: &str) -> RecentItem {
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

fn switch_target(
    fills: &mut ItemFills,
    company_id: i64,
    supplier_id: i64,
    matched: Vec<RecentItem>,
    form: &HashMap<String, String>,
) {
    if supplier_id <= 0 || company_id <= 0 {
        fills.clear_target(form, "order[currency_code]");
    } else {
        fills.finish_target(
            company_id,
            supplier_id,
            matched.clone(),
            form,
            "order[currency_code]",
        );
        fills.matched = matched;
    }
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
    fills.keep_saved(&editor, &form, 3, 7);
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

#[test]
fn changing_supplier_without_base_currency_updates_auto_filled_currency_and_price() {
    let (editor, mut form) = editor("BOLT");
    let row = editor.rows()[0];
    let mut currency_fill = CurrencyFill::default();
    let mut fills = ItemFills::default();

    apply_form(
        &mut form,
        "order[currency_code]",
        &mut currency_fill,
        CurrencyFill {
            company_id: 3,
            supplier_id: 7,
            suggested: String::new(),
        },
    );
    switch_target(
        &mut fills,
        3,
        7,
        vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
        &form,
    );
    run(
        &mut fills,
        &mut form,
        &editor,
        &currency_fill.suggested,
        &[],
    );
    assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("5"));

    apply_form(
        &mut form,
        "order[currency_code]",
        &mut currency_fill,
        CurrencyFill {
            company_id: 3,
            supplier_id: 8,
            suggested: String::new(),
        },
    );
    switch_target(
        &mut fills,
        3,
        8,
        vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
        &form,
    );
    run(
        &mut fills,
        &mut form,
        &editor,
        &currency_fill.suggested,
        &[],
    );
    assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("10"));
}

#[test]
fn clearing_supplier_before_picking_another_does_not_lock_auto_filled_currency() {
    let (editor, mut form) = editor("BOLT");
    let row = editor.rows()[0];
    let mut fills = ItemFills::default();

    switch_target(
        &mut fills,
        3,
        7,
        vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("5"));

    switch_target(&mut fills, 3, 0, Vec::new(), &form);
    run(&mut fills, &mut form, &editor, "", &[]);

    switch_target(
        &mut fills,
        3,
        8,
        vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("10"));
}

#[test]
fn draft_edit_supplier_change_does_not_lock_previous_auto_filled_currency() {
    let (editor, mut form) = editor("BOLT");
    let row = editor.rows()[0];
    form.insert("order[currency_code]".into(), "EUR".into());
    let mut fills = ItemFills::default();

    switch_target(
        &mut fills,
        3,
        7,
        vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "EUR", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("5"));

    switch_target(
        &mut fills,
        3,
        8,
        vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "EUR", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("10"));
}

#[test]
fn changing_supplier_after_apply_form_replaces_currency_adopts_new_item_currency() {
    let (editor, mut form) = editor("BOLT");
    let row = editor.rows()[0];
    let mut currency_fill = CurrencyFill::default();
    let mut fills = ItemFills::default();

    apply_form(
        &mut form,
        "order[currency_code]",
        &mut currency_fill,
        CurrencyFill {
            company_id: 3,
            supplier_id: 7,
            suggested: "EUR".into(),
        },
    );
    switch_target(
        &mut fills,
        3,
        7,
        vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
        &form,
    );
    run(
        &mut fills,
        &mut form,
        &editor,
        &currency_fill.suggested,
        &[],
    );
    assert_eq!(field(&form, "order[currency_code]"), Some("USD"));

    apply_form(
        &mut form,
        "order[currency_code]",
        &mut currency_fill,
        CurrencyFill {
            company_id: 3,
            supplier_id: 8,
            suggested: "GBP".into(),
        },
    );
    assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
    switch_target(
        &mut fills,
        3,
        8,
        vec![recent("BOLT", "Hex bolt", "kg", "12", "JPY")],
        &form,
    );
    run(
        &mut fills,
        &mut form,
        &editor,
        &currency_fill.suggested,
        &[],
    );
    assert_eq!(field(&form, "order[currency_code]"), Some("JPY"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("12"));
}

#[test]
fn typing_a_currency_while_supplier_is_cleared_keeps_it_on_next_supplier() {
    let (editor, mut form) = editor("BOLT");
    let row = editor.rows()[0];
    let mut fills = ItemFills::default();

    switch_target(
        &mut fills,
        3,
        7,
        vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("USD"));

    switch_target(&mut fills, 3, 0, Vec::new(), &form);
    form.insert("order[currency_code]".into(), "CHF".into());
    switch_target(&mut fills, 3, 0, Vec::new(), &form);

    switch_target(
        &mut fills,
        3,
        8,
        vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("CHF"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some(""));
}

#[test]
fn changing_company_without_base_currency_updates_auto_filled_currency_and_price() {
    let (editor, mut form) = editor("BOLT");
    let row = editor.rows()[0];
    let mut fills = ItemFills::default();

    switch_target(
        &mut fills,
        3,
        7,
        vec![recent("BOLT", "Hex bolt", "kg", "5", "USD")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("USD"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("5"));

    switch_target(&mut fills, 4, 0, Vec::new(), &form);
    switch_target(
        &mut fills,
        4,
        9,
        vec![recent("BOLT", "Hex bolt", "kg", "10", "GBP")],
        &form,
    );
    run(&mut fills, &mut form, &editor, "", &[]);
    assert_eq!(field(&form, "order[currency_code]"), Some("GBP"));
    assert_eq!(field(&form, &editor.name(row, "unit_price")), Some("10"));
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
