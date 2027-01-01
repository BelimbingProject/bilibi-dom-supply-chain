//! Live price-agreement hints for the draft purchase order form. The tier
//! match is `prices::usual::matching_agreement`, the same rule a saved blank price uses.
use crate::PriceAgreement;
use rust_decimal::Decimal;

fn valid_currency(raw: &str) -> Option<String> {
    let code = raw.trim().to_ascii_uppercase();
    if code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_uppercase()) {
        Some(code)
    } else {
        None
    }
}

fn match_agreement<'a>(
    agreements: &'a [PriceAgreement],
    currency: &str,
    item_ref: &str,
    quantity: &str,
    today: &str,
) -> Option<&'a PriceAgreement> {
    let currency = valid_currency(currency)?;
    let quantity = Decimal::from_str_exact(quantity.trim())
        .ok()
        .filter(|value| *value > Decimal::ZERO)?;
    crate::prices::usual::matching_agreement(agreements, &currency, item_ref, quantity, today)
}

/// Returns `(placeholder, hint)` for a draft order line's `Unit price` box.
pub(super) fn unit_price_guidance(
    agreements: &[PriceAgreement],
    has_supplier: bool,
    currency: &str,
    item_ref: &str,
    quantity: &str,
    entered: &str,
    today: &str,
) -> (Option<String>, String) {
    if let Some(matched) = match_agreement(agreements, currency, item_ref, quantity, today) {
        let price = super::format_price(matched.unit_price);
        return (
            Some(format!("Agreed: {} {price}", matched.currency_code)),
            if entered.trim().is_empty() {
                "Leave blank to use the agreed price.".into()
            } else {
                format!("Agreed price: {} {price}", matched.currency_code)
            },
        );
    }
    if !entered.trim().is_empty() {
        return (None, String::new());
    }
    let has_qty = Decimal::from_str_exact(quantity.trim())
        .ok()
        .is_some_and(|value| value > Decimal::ZERO);
    if has_supplier && !item_ref.trim().is_empty() && valid_currency(currency).is_some() && has_qty
    {
        return (None, "Enter a price for this item.".into());
    }
    (
        None,
        "Leave blank to use the supplier price agreement.".into(),
    )
}
