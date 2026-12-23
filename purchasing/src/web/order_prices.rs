//! Live price-agreement hints and item reference suggestions for the draft
//! purchase order form. Mirrors `prices::quote` so the live hint agrees with
//! what saving the order will resolve.
use crate::PriceAgreement;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

pub(super) fn utc_today() -> String {
    jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

fn valid_currency(raw: &str) -> Option<String> {
    let code = raw.trim().to_ascii_uppercase();
    if code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_uppercase()) {
        Some(code)
    } else {
        None
    }
}

fn is_active_on(agreement: &PriceAgreement, today: &str) -> bool {
    agreement.active
        && agreement.effective_on.as_str() <= today
        && agreement
            .effective_until
            .as_deref()
            .is_none_or(|until| until >= today)
}

/// Distinct agreed item references for the selected supplier (and currency when
/// valid), deduplicated case-insensitively while preserving stored casing.
pub(super) fn item_ref_suggestions(
    agreements: &[PriceAgreement],
    currency: &str,
    today: &str,
) -> Vec<String> {
    let currency = valid_currency(currency);
    let mut items: BTreeMap<String, String> = BTreeMap::new();
    for agreement in agreements {
        if !is_active_on(agreement, today) {
            continue;
        }
        if currency
            .as_deref()
            .is_some_and(|code| !agreement.currency_code.eq_ignore_ascii_case(code))
        {
            continue;
        }
        items
            .entry(agreement.external_item_ref.to_lowercase())
            .or_insert_with(|| agreement.external_item_ref.clone());
    }
    items.into_values().collect()
}

fn match_agreement<'a>(
    agreements: &'a [PriceAgreement],
    currency: &str,
    item_ref: &str,
    quantity: &str,
    today: &str,
) -> Option<&'a PriceAgreement> {
    let currency = valid_currency(currency)?;
    let item = item_ref.trim();
    if item.is_empty() {
        return None;
    }
    let item_lower = item.to_lowercase();
    let qty = Decimal::from_str_exact(quantity.trim())
        .ok()
        .filter(|value| *value > Decimal::ZERO)?;
    agreements
        .iter()
        .filter(|agreement| {
            is_active_on(agreement, today)
                && agreement.currency_code.eq_ignore_ascii_case(&currency)
                && agreement.external_item_ref.to_lowercase() == item_lower
                && agreement.min_quantity <= qty
                && agreement.max_quantity.is_none_or(|max| qty < max)
        })
        .max_by(|a, b| {
            (a.min_quantity, a.effective_on.as_str(), a.id).cmp(&(
                b.min_quantity,
                b.effective_on.as_str(),
                b.id,
            ))
        })
}

/// Returns `(placeholder, hint)` for a draft order line's `Unit price` box.
pub(super) fn unit_price_guidance(
    agreements: &[PriceAgreement],
    has_supplier: bool,
    currency: &str,
    item_ref: &str,
    quantity: &str,
    today: &str,
) -> (Option<String>, String) {
    if let Some(matched) = match_agreement(agreements, currency, item_ref, quantity, today) {
        let price = super::format_price(matched.unit_price);
        return (
            Some(format!("Agreed: {price} {}", matched.currency_code)),
            format!(
                "Agreed price: {price} {} (leave blank to use it).",
                matched.currency_code
            ),
        );
    }
    let has_qty = Decimal::from_str_exact(quantity.trim())
        .ok()
        .is_some_and(|value| value > Decimal::ZERO);
    if has_supplier && !item_ref.trim().is_empty() && valid_currency(currency).is_some() && has_qty
    {
        return (
            None,
            "No active price agreement matches, so enter a unit price.".into(),
        );
    }
    (
        None,
        "Leave blank to use the supplier price agreement.".into(),
    )
}
