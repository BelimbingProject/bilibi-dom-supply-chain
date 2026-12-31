//! The lines an approver reads above the amount: what is bought, how much,
//! the unit price, and how that price compares with last time.
use crate::usual::{self, EarlierPrice};
use crate::{Order, Request};
use bilibi_database::Result;
use bilibi_principal_directory::{PrincipalDirectory, PrincipalKind, PrincipalRef, Query};
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalSummary;
use rust_decimal::Decimal;
use std::collections::HashMap;
use tokio_postgres::Transaction;

const LINE_BUDGET: usize = 20;

struct ComparedLine {
    description: String,
    item_ref: Option<String>,
    quantity: Decimal,
    unit: String,
    unit_price: Option<Decimal>,
    currency: String,
    minor_units: u32,
}

const RESERVED: &[&str] = &[
    "Supplier",
    "Purchase order number",
    "Amount",
    "Supplier reference",
    "Deliver to",
    "Expected delivery",
    "Amendment",
    "Prepared by",
    "Requested by",
    "Title",
    "Category",
    "Needed by",
    "More lines",
];

fn clip_label(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|ch| *ch != '\n' && *ch != '\r' && *ch != '\0')
        .collect();
    let mut out = String::new();
    for ch in cleaned.trim().chars() {
        if out.len() + ch.len_utf8() > 255 {
            break;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

fn take_label(label: String, seen: &mut HashMap<String, u32>) -> String {
    if !seen.contains_key(&label) {
        seen.insert(label.clone(), 1);
        return label;
    }
    for number in 2..1000 {
        let candidate = clip_label(&format!("{label} ({number})"));
        if !candidate.is_empty() && !seen.contains_key(&candidate) {
            seen.insert(candidate.clone(), 1);
            return candidate;
        }
    }
    let fallback = clip_label(&format!("Item {}", seen.len()));
    seen.insert(fallback.clone(), 1);
    fallback
}

fn line_label(index: usize, seen: &mut HashMap<String, u32>) -> String {
    take_label(format!("Line {}", index + 1), seen)
}

fn item_heading(line: &ComparedLine) -> String {
    let name = plain(line.description.trim());
    let item = line
        .item_ref
        .as_deref()
        .map(|item| plain(item.trim()))
        .unwrap_or_default();
    match (name.is_empty(), item.is_empty()) {
        (false, false) => format!("{name} ({item}). "),
        (false, true) => format!("{name}. "),
        (true, false) => format!("{item}. "),
        (true, true) => String::new(),
    }
}

fn plain(value: &str) -> String {
    value
        .chars()
        .filter(|ch| *ch != '\0' && *ch != '\n' && *ch != '\r')
        .collect()
}

fn per(unit: &str) -> String {
    let unit = unit.trim();
    if unit.is_empty() {
        String::new()
    } else {
        format!(" per {unit}")
    }
}

fn comparison(line: &ComparedLine, earlier: Option<&EarlierPrice>) -> String {
    let has_item = line
        .item_ref
        .as_deref()
        .is_some_and(|item| !item.trim().is_empty());
    if !has_item {
        return String::new();
    }
    let Some(earlier) = earlier else {
        return " No earlier order.".into();
    };
    let last = bilibi_locale::unit_price(earlier.unit_price, line.minor_units);
    let currency = earlier.currency_code.to_ascii_uppercase();
    let same_unit = line.unit.trim().eq_ignore_ascii_case(earlier.unit.trim());
    let same_currency = line.currency.eq_ignore_ascii_case(&earlier.currency_code);
    // Name the unit. A bare amount is easy to read as the previous total.
    let priced = |unit: &str| {
        let each = per(unit);
        if each.is_empty() {
            " each".to_owned()
        } else {
            each
        }
    };
    let mut sentence = if same_unit && same_currency {
        let each = priced(line.unit.trim());
        match line.unit_price {
            Some(price) if price == earlier.unit_price => " Same unit price as last time.".into(),
            Some(price) if price < earlier.unit_price => {
                format!(" Down from {last} {currency}{each}.")
            }
            Some(_) => format!(" Up from {last} {currency}{each}."),
            None => format!(" Last unit price {last} {currency}{each}."),
        }
    } else {
        let each = priced(earlier.unit.trim());
        format!(" Last time {last} {currency}{each}.")
    };
    if !earlier.same_supplier {
        let name = plain(earlier.supplier_name.trim());
        if !name.is_empty() {
            sentence.push_str(&format!(" Last supplier {name}."));
        }
    }
    sentence
}

fn cap_value(mut text: String) -> String {
    text.retain(|ch| ch != '\0');
    if text.len() <= 4096 {
        return text;
    }
    let mut end = 4096;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

fn line_value(line: &ComparedLine, earlier: &HashMap<String, EarlierPrice>) -> String {
    let quantity = line.quantity.normalize().to_string();
    let unit = line.unit.trim();
    let body = if let Some(price) = line.unit_price {
        let shown = bilibi_locale::unit_price(price, line.minor_units);
        let currency = line.currency.to_ascii_uppercase();
        if unit.is_empty() {
            format!("{quantity} at {shown} {currency}")
        } else {
            format!("{quantity} {unit} at {shown} {currency} per {unit}")
        }
    } else if unit.is_empty() {
        quantity
    } else {
        format!("{quantity} {unit}")
    };
    let previous = line
        .item_ref
        .as_deref()
        .map(usual::item_key)
        .filter(|key| !key.is_empty())
        .and_then(|key| earlier.get(&key));
    cap_value(format!(
        "{}{body}.{}",
        item_heading(line),
        comparison(line, previous)
    ))
}

fn line_facts(
    lines: &[ComparedLine],
    earlier: &HashMap<String, EarlierPrice>,
) -> Vec<ApprovalSummary> {
    let mut seen: HashMap<String, u32> = RESERVED
        .iter()
        .map(|label| ((*label).to_owned(), 1))
        .collect();
    let mut facts = Vec::new();
    for (index, line) in lines.iter().take(LINE_BUDGET).enumerate() {
        facts.push(ApprovalSummary {
            label: line_label(index, &mut seen),
            value: line_value(line, earlier),
        });
    }
    let more = lines.len().saturating_sub(LINE_BUDGET);
    if more > 0 {
        // Reserved before the lines, so a line cannot take this label.
        facts.push(ApprovalSummary {
            label: "More lines".into(),
            value: format!("{more} more on the order."),
        });
    }
    facts
}

pub(crate) async fn order_lines(
    sql: &Transaction<'_>,
    tenant: i64,
    order: &Order,
) -> Result<Vec<ApprovalSummary>> {
    let current: Vec<&crate::OrderLine> = order
        .lines
        .iter()
        .filter(|line| line.superseded_by_amendment_id.is_none())
        .collect();
    let refs: Vec<String> = current
        .iter()
        .filter_map(|line| line.external_item_ref.clone())
        .collect();
    let earlier = usual::earlier_prices(
        sql,
        tenant,
        order.company_id,
        Some(order.id),
        order.supplier_id,
        &refs,
    )
    .await?;
    let compared = current
        .iter()
        .map(|line| ComparedLine {
            description: line.description.clone(),
            item_ref: line.external_item_ref.clone(),
            quantity: line.quantity,
            unit: line.unit.clone(),
            unit_price: Some(line.unit_price),
            currency: order.currency_code.clone(),
            minor_units: order.minor_units,
        })
        .collect::<Vec<_>>();
    Ok(line_facts(&compared, &earlier))
}

pub(crate) async fn request_lines(
    sql: &Transaction<'_>,
    tenant: i64,
    request: &Request,
    currency: &str,
) -> Result<Vec<ApprovalSummary>> {
    let refs: Vec<String> = request
        .lines
        .iter()
        .filter_map(|line| line.external_item_ref.clone())
        .collect();
    let earlier = usual::earlier_prices(sql, tenant, request.company_id, None, 0, &refs).await?;
    let compared = request
        .lines
        .iter()
        .map(|line| ComparedLine {
            description: line.description.clone(),
            item_ref: line.external_item_ref.clone(),
            quantity: line.quantity,
            unit: line.unit.clone(),
            unit_price: line.estimated_unit_price,
            currency: currency.to_owned(),
            minor_units: request.minor_units,
        })
        .collect::<Vec<_>>();
    Ok(line_facts(&compared, &earlier))
}

/// The name shown for the person who asked. None when there is no account.
pub(crate) async fn account_label(
    directory: &PrincipalDirectory,
    sql: &Transaction<'_>,
    scope: &Scope,
    user_id: i64,
    impersonator_id: Option<i64>,
) -> Option<String> {
    if user_id <= 0 {
        return None;
    }
    let user = PrincipalRef::new(PrincipalKind::User, user_id).ok()?;
    let impersonator = impersonator_id.filter(|&id| id > 0).and_then(|id| {
        PrincipalRef::new(PrincipalKind::User, id)
            .ok()
            .map(|principal| (id, principal))
    });
    let mut refs = vec![user];
    if let Some((_, principal)) = impersonator.filter(|&(id, _)| id != user_id) {
        refs.push(principal);
    }
    let ranked = directory
        .rank(sql, scope, &refs, &Query::default())
        .await
        .ok();
    let label = |principal: PrincipalRef| {
        ranked
            .as_ref()
            .map_or_else(|| principal.durable_label(), |names| names.label(principal))
    };
    let mut names = HashMap::new();
    names.insert(user_id, label(user));
    if let Some((impersonator_id, principal)) = impersonator {
        names.insert(impersonator_id, label(principal));
    }
    Some(crate::web::actor_label(&names, user_id, impersonator_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(
        description: &str,
        item: Option<&str>,
        quantity: &str,
        price: Option<&str>,
    ) -> ComparedLine {
        ComparedLine {
            description: description.into(),
            item_ref: item.map(str::to_owned),
            quantity: Decimal::from_str_exact(quantity).unwrap(),
            unit: "kg".into(),
            unit_price: price.map(|price| Decimal::from_str_exact(price).unwrap()),
            currency: "USD".into(),
            minor_units: 2,
        }
    }

    fn earlier(
        price: &str,
        currency: &str,
        unit: &str,
        supplier: &str,
        same: bool,
    ) -> EarlierPrice {
        EarlierPrice {
            unit_price: Decimal::from_str_exact(price).unwrap(),
            currency_code: currency.into(),
            unit: unit.into(),
            supplier_name: supplier.into(),
            same_supplier: same,
        }
    }

    #[test]
    fn a_line_says_what_changed_since_last_time() {
        let lines = vec![line("Hex bolt", Some("BOLT"), "10", Some("4"))];
        let mut earlier_prices = HashMap::new();
        earlier_prices.insert("bolt".into(), earlier("5", "USD", "kg", "", true));
        let facts = line_facts(&lines, &earlier_prices);
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10 kg at 4.00 USD per kg. Down from 5.00 USD per kg."
        );
    }

    #[test]
    fn the_last_unit_price_names_its_unit() {
        let mut earlier_prices = HashMap::new();
        earlier_prices.insert("bolt".into(), earlier("5", "USD", "kg", "", true));
        let same = vec![line("Hex bolt", Some("BOLT"), "10", Some("5"))];
        let facts = line_facts(&same, &earlier_prices);
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10 kg at 5.00 USD per kg. Same unit price as last time."
        );
        let up = vec![line("Hex bolt", Some("BOLT"), "10", Some("8"))];
        let facts = line_facts(&up, &earlier_prices);
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10 kg at 8.00 USD per kg. Up from 5.00 USD per kg."
        );
    }

    #[test]
    fn a_different_supplier_is_named_and_not_called_up_or_down() {
        let lines = vec![line("Hex bolt", Some("BOLT"), "2", Some("4"))];
        let mut earlier_prices = HashMap::new();
        earlier_prices.insert(
            "bolt".into(),
            earlier("3", "EUR", "box", "North Mill", false),
        );
        let facts = line_facts(&lines, &earlier_prices);
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 2 kg at 4.00 USD per kg. Last time 3.00 EUR per box. Last supplier North Mill."
        );
    }

    #[test]
    fn no_item_reference_skips_the_comparison() {
        let lines = vec![line("Tape", None, "1", Some("2"))];
        let facts = line_facts(&lines, &HashMap::new());
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(facts[0].value, "Tape. 1 kg at 2.00 USD per kg.");
    }

    #[test]
    fn past_twenty_lines_the_rest_are_one_fact() {
        let lines: Vec<_> = (0..25)
            .map(|n| line(&format!("Item {n}"), Some("X"), "1", Some("1")))
            .collect();
        let facts = line_facts(&lines, &HashMap::new());
        assert_eq!(facts.len(), 21);
        assert_eq!(facts[20].label, "More lines");
        assert_eq!(facts[20].value, "5 more on the order.");
    }

    #[test]
    fn a_header_word_does_not_become_a_second_amount() {
        let lines = vec![line("Amount", Some("AMT"), "1", Some("1"))];
        let facts = line_facts(&lines, &HashMap::new());
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(
            facts[0].value,
            "Amount (AMT). 1 kg at 1.00 USD per kg. No earlier order."
        );
    }
}
