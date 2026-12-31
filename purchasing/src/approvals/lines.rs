//! The lines an approver reads above the amount: what is bought, how much,
//! the unit price, and how that price compares with last time.
use crate::prices::usual::{self, EarlierPrice};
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
    let last = bilibi_locale::unit_price(earlier.unit_price, earlier.minor_units);
    let currency = earlier.currency_code.to_ascii_uppercase();
    let same_unit = line.unit.trim().to_lowercase() == earlier.unit.trim().to_lowercase();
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

fn line_value(line: &ComparedLine, earlier: Option<&HashMap<String, EarlierPrice>>) -> String {
    let quantity = bilibi_locale::quantity(line.quantity);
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
    let compared = match earlier {
        Some(earlier) => {
            let previous = line
                .item_ref
                .as_deref()
                .map(usual::item_key)
                .filter(|key| !key.is_empty())
                .and_then(|key| earlier.get(&key));
            comparison(line, previous)
        }
        None => String::new(),
    };
    cap_value(format!("{}{body}.{compared}", item_heading(line)))
}

fn line_facts(
    lines: &[ComparedLine],
    earlier: Option<&HashMap<String, EarlierPrice>>,
    noun: &str,
) -> Vec<ApprovalSummary> {
    let mut facts = Vec::new();
    for (index, line) in lines.iter().take(LINE_BUDGET).enumerate() {
        facts.push(ApprovalSummary {
            label: format!("Line {}", index + 1),
            value: line_value(line, earlier),
        });
    }
    let more = lines.len().saturating_sub(LINE_BUDGET);
    if more > 0 {
        facts.push(ApprovalSummary {
            label: "More lines".into(),
            value: format!(
                "{} more on the {noun}.",
                bilibi_locale::quantity(Decimal::from(more))
            ),
        });
    }
    facts
}

async fn load_earlier(
    sql: &Transaction<'_>,
    scope: &Scope,
    company_id: i64,
    order_id: Option<i64>,
    supplier_id: i64,
    refs: &[String],
) -> Result<HashMap<String, EarlierPrice>> {
    let mut earlier =
        usual::earlier_prices(sql, scope.tenant(), company_id, order_id, supplier_id, refs).await?;
    let mut units = crate::money::MinorUnits::default();
    for price in earlier.values_mut() {
        price.minor_units = units.of(sql, scope, &price.currency_code).await?;
    }
    Ok(earlier)
}

pub(crate) async fn order_lines(
    sql: &Transaction<'_>,
    scope: &Scope,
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
    let earlier = load_earlier(
        sql,
        scope,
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
    Ok(line_facts(&compared, Some(&earlier), "order"))
}

pub(crate) async fn request_lines(
    sql: &Transaction<'_>,
    scope: &Scope,
    request: &Request,
    currency: &str,
    compare: bool,
) -> Result<Vec<ApprovalSummary>> {
    let earlier = if compare {
        let refs: Vec<String> = request
            .lines
            .iter()
            .filter_map(|line| line.external_item_ref.clone())
            .collect();
        Some(load_earlier(sql, scope, request.company_id, None, 0, &refs).await?)
    } else {
        None
    };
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
    Ok(line_facts(&compared, earlier.as_ref(), "request"))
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
        minor_units: u32,
        unit: &str,
        supplier: &str,
        same: bool,
    ) -> EarlierPrice {
        EarlierPrice {
            unit_price: Decimal::from_str_exact(price).unwrap(),
            currency_code: currency.into(),
            minor_units,
            unit: unit.into(),
            supplier_name: supplier.into(),
            same_supplier: same,
        }
    }

    #[test]
    fn a_line_says_what_changed_since_last_time() {
        let lines = vec![line("Hex bolt", Some("BOLT"), "10", Some("4"))];
        let mut earlier_prices = HashMap::new();
        earlier_prices.insert("bolt".into(), earlier("5", "USD", 2, "kg", "", true));
        let facts = line_facts(&lines, Some(&earlier_prices), "order");
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10 kg at 4.00 USD per kg. Down from 5.00 USD per kg."
        );
    }

    #[test]
    fn the_last_unit_price_names_its_unit() {
        let mut earlier_prices = HashMap::new();
        earlier_prices.insert("bolt".into(), earlier("5", "USD", 2, "kg", "", true));
        let same = vec![line("Hex bolt", Some("BOLT"), "10", Some("5"))];
        let facts = line_facts(&same, Some(&earlier_prices), "order");
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10 kg at 5.00 USD per kg. Same unit price as last time."
        );
        let up = vec![line("Hex bolt", Some("BOLT"), "10", Some("8"))];
        let facts = line_facts(&up, Some(&earlier_prices), "order");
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
            earlier("3", "EUR", 2, "box", "North Mill", false),
        );
        let facts = line_facts(&lines, Some(&earlier_prices), "order");
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 2 kg at 4.00 USD per kg. Last time 3.00 EUR per box. Last supplier North Mill."
        );
    }

    #[test]
    fn earlier_price_uses_its_own_currency_decimals() {
        let mut jpy_line = line("Hex bolt", Some("BOLT"), "10000", Some("500"));
        jpy_line.currency = "JPY".into();
        jpy_line.minor_units = 0;
        let mut earlier_usd = HashMap::new();
        earlier_usd.insert("bolt".into(), earlier("5", "USD", 2, "kg", "", true));
        let facts = line_facts(&[jpy_line], Some(&earlier_usd), "order");
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10,000 kg at 500 JPY per kg. Last time 5.00 USD per kg."
        );

        let usd_line = line("Hex bolt", Some("BOLT"), "10", Some("5"));
        let mut earlier_jpy = HashMap::new();
        earlier_jpy.insert("bolt".into(), earlier("500", "JPY", 0, "kg", "", true));
        let facts = line_facts(&[usd_line], Some(&earlier_jpy), "order");
        assert_eq!(
            facts[0].value,
            "Hex bolt (BOLT). 10 kg at 5.00 USD per kg. Last time 500 JPY per kg."
        );
    }

    #[test]
    fn withheld_comparison_omits_prior_order_and_supplier() {
        let lines = vec![line("Hex bolt", Some("BOLT"), "10", Some("4"))];
        let facts = line_facts(&lines, None, "request");
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(facts[0].value, "Hex bolt (BOLT). 10 kg at 4.00 USD per kg.");
    }

    #[test]
    fn no_item_reference_skips_the_comparison() {
        let lines = vec![line("Tape", None, "1", Some("2"))];
        let facts = line_facts(&lines, Some(&HashMap::new()), "order");
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(facts[0].value, "Tape. 1 kg at 2.00 USD per kg.");
    }

    #[test]
    fn past_twenty_lines_the_rest_are_one_fact() {
        let lines: Vec<_> = (0..25)
            .map(|n| line(&format!("Item {n}"), Some("X"), "1", Some("1")))
            .collect();
        let order_facts = line_facts(&lines, Some(&HashMap::new()), "order");
        assert_eq!(order_facts.len(), 21);
        assert_eq!(order_facts[20].label, "More lines");
        assert_eq!(order_facts[20].value, "5 more on the order.");
        let request_facts = line_facts(&lines, None, "request");
        assert_eq!(request_facts[20].label, "More lines");
        assert_eq!(request_facts[20].value, "5 more on the request.");
    }

    #[test]
    fn a_header_word_does_not_become_a_second_amount() {
        let lines = vec![line("Amount", Some("AMT"), "1", Some("1"))];
        let facts = line_facts(&lines, Some(&HashMap::new()), "order");
        assert_eq!(facts[0].label, "Line 1");
        assert_eq!(
            facts[0].value,
            "Amount (AMT). 1 kg at 1.00 USD per kg. No earlier order."
        );
    }
}
