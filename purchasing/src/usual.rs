//! What a buyer usually means by an item reference: the supplier's latest
//! order line for the name and unit, and the price agreement in force or that
//! line's price. An approver's "last time" uses the same lines.
use crate::prices::PriceAgreement;
use bilibi_database::Result;
use rust_decimal::Decimal;
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

/// The latest approved-or-later line a supplier sold for one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecentItem {
    pub(crate) item_ref: String,
    pub(crate) description: String,
    pub(crate) unit: String,
    pub(crate) unit_price: Decimal,
    pub(crate) currency_code: String,
}

/// A unit price this company paid for an item before the line being judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EarlierPrice {
    pub(crate) unit_price: Decimal,
    pub(crate) currency_code: String,
    pub(crate) minor_units: u32,
    pub(crate) unit: String,
    pub(crate) supplier_name: String,
    pub(crate) same_supplier: bool,
}

/// Name, unit and price to offer for an item the buyer just chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsualItem {
    pub(crate) description: String,
    pub(crate) unit: String,
    pub(crate) unit_price: Option<Decimal>,
    pub(crate) currency_code: Option<String>,
}

pub(crate) fn item_key(item_ref: &str) -> String {
    item_ref.trim().to_lowercase()
}

fn valid_currency(raw: &str) -> Option<&str> {
    let currency = raw.trim();
    (currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .then_some(currency)
}

pub(crate) fn agreement_live(agreement: &PriceAgreement, today: &str) -> bool {
    agreement.active
        && agreement.effective_on.as_str() <= today
        && agreement
            .effective_until
            .as_deref()
            .is_none_or(|until| until >= today)
}

fn same_item(agreement: &PriceAgreement, item_ref: &str) -> bool {
    item_key(&agreement.external_item_ref) == item_key(item_ref)
}

/// The active agreement with the greatest minimum at or below `quantity`, then
/// the latest effective date. The same tier rule a blank order-line price uses.
pub(crate) fn matching_agreement<'a>(
    agreements: &'a [PriceAgreement],
    currency: &str,
    item_ref: &str,
    quantity: Decimal,
    today: &str,
) -> Option<&'a PriceAgreement> {
    let Some(currency) = valid_currency(currency) else {
        return None;
    };
    if item_ref.trim().is_empty() || quantity <= Decimal::ZERO {
        return None;
    }
    agreements
        .iter()
        .filter(|agreement| {
            agreement_live(agreement, today)
                && agreement.currency_code.eq_ignore_ascii_case(currency)
                && same_item(agreement, item_ref)
                && agreement.min_quantity <= quantity
                && agreement.max_quantity.is_none_or(|max| quantity < max)
        })
        .max_by(|left, right| {
            (left.min_quantity, left.effective_on.as_str(), left.id).cmp(&(
                right.min_quantity,
                right.effective_on.as_str(),
                right.id,
            ))
        })
}

/// The active agreement whose minimum is zero, for a line with no quantity yet.
pub(crate) fn shelf_agreement<'a>(
    agreements: &'a [PriceAgreement],
    currency: &str,
    item_ref: &str,
    today: &str,
) -> Option<&'a PriceAgreement> {
    let Some(currency) = valid_currency(currency) else {
        return None;
    };
    if item_ref.trim().is_empty() {
        return None;
    }
    agreements
        .iter()
        .filter(|agreement| {
            agreement_live(agreement, today)
                && agreement.currency_code.eq_ignore_ascii_case(currency)
                && same_item(agreement, item_ref)
                && agreement.min_quantity == Decimal::ZERO
                && agreement.max_quantity.is_none_or(|max| max > Decimal::ZERO)
        })
        .max_by(|left, right| {
            (left.effective_on.as_str(), left.id).cmp(&(right.effective_on.as_str(), right.id))
        })
}

fn price_in(
    agreements: &[PriceAgreement],
    recent: Option<&RecentItem>,
    currency: &str,
    item_ref: &str,
    quantity: Option<Decimal>,
    today: &str,
) -> Option<Decimal> {
    let agreed = match quantity {
        Some(quantity) => matching_agreement(agreements, currency, item_ref, quantity, today)
            .map(|row| row.unit_price),
        None => shelf_agreement(agreements, currency, item_ref, today).map(|row| row.unit_price),
    };
    agreed.or_else(|| {
        recent
            .filter(|row| row.currency_code.eq_ignore_ascii_case(currency))
            .map(|row| row.unit_price)
    })
}

fn latest_other_currency<'a>(
    agreements: &'a [PriceAgreement],
    item_ref: &str,
    quantity: Option<Decimal>,
    today: &str,
) -> Option<&'a str> {
    agreements
        .iter()
        .filter(|agreement| {
            agreement_live(agreement, today) && same_item(agreement, item_ref) && {
                match quantity {
                    Some(quantity) => {
                        agreement.min_quantity <= quantity
                            && agreement.max_quantity.is_none_or(|max| quantity < max)
                    }
                    None => {
                        agreement.min_quantity == Decimal::ZERO
                            && agreement.max_quantity.is_none_or(|max| max > Decimal::ZERO)
                    }
                }
            }
        })
        .max_by(|left, right| {
            (left.effective_on.as_str(), left.id).cmp(&(right.effective_on.as_str(), right.id))
        })
        .map(|agreement| agreement.currency_code.as_str())
}

/// `None` when the item has no known name, unit or price. `allow_other_currency`
/// is false when the order currency must stay as given (or stay blank): the
/// name and unit still fill, and a price in another currency does not.
pub(crate) fn usual_item(
    item_ref: &str,
    quantity: Option<Decimal>,
    preferred_currency: Option<&str>,
    allow_other_currency: bool,
    today: &str,
    agreements: &[PriceAgreement],
    recent: &[RecentItem],
) -> Option<UsualItem> {
    let key = item_key(item_ref);
    if key.is_empty() {
        return None;
    }
    let recent = recent.iter().find(|row| item_key(&row.item_ref) == key);
    let description = recent
        .map(|row| row.description.clone())
        .unwrap_or_default();
    let unit = recent.map(|row| row.unit.clone()).unwrap_or_default();
    let mut chosen: Option<(String, Decimal)> = None;
    if let Some(currency) = preferred_currency.and_then(valid_currency) {
        if let Some(price) = price_in(agreements, recent, currency, item_ref, quantity, today) {
            chosen = Some((currency.to_ascii_uppercase(), price));
        }
    }
    if chosen.is_none() && allow_other_currency {
        if let Some(row) = recent {
            if let Some(price) = price_in(
                agreements,
                recent,
                &row.currency_code,
                item_ref,
                quantity,
                today,
            ) {
                chosen = Some((row.currency_code.to_ascii_uppercase(), price));
            }
        }
        if chosen.is_none() {
            if let Some(currency) = latest_other_currency(agreements, item_ref, quantity, today) {
                if let Some(price) =
                    price_in(agreements, recent, currency, item_ref, quantity, today)
                {
                    chosen = Some((currency.to_ascii_uppercase(), price));
                }
            }
        }
    }
    if description.trim().is_empty() && unit.trim().is_empty() && chosen.is_none() {
        return None;
    }
    Some(UsualItem {
        description,
        unit,
        unit_price: chosen.as_ref().map(|(_, price)| *price),
        currency_code: chosen.map(|(currency, _)| currency),
    })
}

fn recent_from(row: &Row) -> Result<RecentItem> {
    Ok(RecentItem {
        item_ref: row.try_get(0)?,
        description: row.try_get(1)?,
        unit: row.try_get(2)?,
        unit_price: row.try_get(3)?,
        currency_code: row.try_get(4)?,
    })
}

fn keys(refs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in refs {
        let key = item_key(item);
        if !key.is_empty() && !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

const RECENT_SQL: &str = "\
SELECT item_ref, description, unit, unit_price, currency_code FROM (
  SELECT DISTINCT ON (lower(l.external_item_ref))
    l.external_item_ref AS item_ref, l.description, l.unit, l.unit_price, o.currency_code, o.id AS order_id
  FROM supply_chain_purchasing_order_lines l
  JOIN supply_chain_purchasing_orders o
    ON o.tenant_id = l.tenant_id AND o.company_id = l.company_id AND o.id = l.order_id
  WHERE l.tenant_id = $1 AND l.company_id = $2 AND o.supplier_id = $3
    AND l.superseded_by_amendment_id IS NULL
    AND l.external_item_ref IS NOT NULL AND l.external_item_ref <> ''
    AND o.status IN ('approved', 'sent', 'partially_received', 'closed')
  ORDER BY lower(l.external_item_ref), o.id DESC, l.id DESC
) latest ORDER BY order_id DESC LIMIT 50";

/// The fifty most recent distinct items this supplier has on a real order.
pub(crate) async fn recent_suggestions(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    supplier: i64,
) -> Result<Vec<RecentItem>> {
    if supplier <= 0 || company <= 0 {
        return Ok(Vec::new());
    }
    let rows = client
        .query(RECENT_SQL, &[&tenant, &company, &supplier])
        .await?;
    rows.iter().map(recent_from).collect()
}

const NAMED_SQL: &str = "\
SELECT DISTINCT ON (lower(l.external_item_ref))
  l.external_item_ref, l.description, l.unit, l.unit_price, o.currency_code
FROM supply_chain_purchasing_order_lines l
JOIN supply_chain_purchasing_orders o
  ON o.tenant_id = l.tenant_id AND o.company_id = l.company_id AND o.id = l.order_id
WHERE l.tenant_id = $1 AND l.company_id = $2 AND o.supplier_id = $3
  AND l.superseded_by_amendment_id IS NULL
  AND l.external_item_ref IS NOT NULL AND l.external_item_ref <> ''
  AND o.status IN ('approved', 'sent', 'partially_received', 'closed')
  AND lower(l.external_item_ref) = ANY($4::text[])
ORDER BY lower(l.external_item_ref), o.id DESC, l.id DESC";

/// The latest line for each of `refs`, including an item outside the suggestion list.
pub(crate) async fn items_named(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    supplier: i64,
    refs: &[String],
) -> Result<Vec<RecentItem>> {
    let keys = keys(refs);
    if supplier <= 0 || company <= 0 || keys.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(NAMED_SQL, &[&tenant, &company, &supplier, &keys])
        .await?;
    rows.iter().map(recent_from).collect()
}

const SUPERSEDED_SQL: &str = "\
SELECT DISTINCT ON (lower(l.external_item_ref))
  l.external_item_ref, l.unit_price, l.unit, o.currency_code
FROM supply_chain_purchasing_order_lines l
JOIN supply_chain_purchasing_orders o
  ON o.tenant_id = l.tenant_id AND o.company_id = l.company_id AND o.id = l.order_id
JOIN supply_chain_purchasing_order_amendments s
  ON s.tenant_id = l.tenant_id AND s.company_id = l.company_id
 AND s.order_id = l.order_id AND s.id = l.superseded_by_amendment_id
WHERE l.tenant_id = $1 AND l.company_id = $2 AND l.order_id = $3
  AND l.superseded_by_amendment_id IS NOT NULL
  AND l.external_item_ref IS NOT NULL AND l.external_item_ref <> ''
  AND lower(l.external_item_ref) = ANY($4::text[])
  AND (
    l.amendment_id IS NULL
    OR (
      SELECT e.to_status
      FROM supply_chain_purchasing_order_events e
      WHERE e.tenant_id = l.tenant_id AND e.company_id = l.company_id
        AND e.order_id = l.order_id AND e.occurred_at < s.occurred_at
      ORDER BY e.id DESC LIMIT 1
    ) IN ('approved', 'sent')
  )
ORDER BY lower(l.external_item_ref), l.id DESC";

const EARLIER_SQL: &str = "\
SELECT DISTINCT ON (lower(l.external_item_ref))
  l.external_item_ref, l.unit_price, l.unit, o.currency_code, s.name,
  (o.supplier_id = $5) AS same_supplier
FROM supply_chain_purchasing_order_lines l
JOIN supply_chain_purchasing_orders o
  ON o.tenant_id = l.tenant_id AND o.company_id = l.company_id AND o.id = l.order_id
JOIN supply_chain_purchasing_suppliers s
  ON s.tenant_id = o.tenant_id AND s.company_id = o.company_id AND s.id = o.supplier_id
WHERE l.tenant_id = $1 AND l.company_id = $2
  AND l.superseded_by_amendment_id IS NULL
  AND l.external_item_ref IS NOT NULL AND l.external_item_ref <> ''
  AND o.status IN ('approved', 'sent', 'partially_received', 'closed')
  AND ($4::bigint IS NULL OR o.id <> $4)
  AND lower(l.external_item_ref) = ANY($3::text[])
ORDER BY lower(l.external_item_ref),
  CASE WHEN $5 > 0 AND o.supplier_id = $5 THEN 0 ELSE 1 END,
  o.id DESC, l.id DESC";

fn remember(map: &mut HashMap<String, EarlierPrice>, item: String, price: EarlierPrice) {
    let key = item_key(&item);
    if key.is_empty() || map.contains_key(&key) {
        return;
    }
    map.insert(key, price);
}

/// Previous price of each item. A changed order prefers its own last approved
/// superseded line; otherwise the latest other approved order, this supplier first.
pub(crate) async fn earlier_prices(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: Option<i64>,
    supplier_id: i64,
    refs: &[String],
) -> Result<HashMap<String, EarlierPrice>> {
    let keys = keys(refs);
    let mut map = HashMap::new();
    if company <= 0 || keys.is_empty() {
        return Ok(map);
    }
    if let Some(order_id) = order_id.filter(|id| *id > 0) {
        let rows = client
            .query(SUPERSEDED_SQL, &[&tenant, &company, &order_id, &keys])
            .await?;
        for row in &rows {
            let item: String = row.try_get(0)?;
            remember(
                &mut map,
                item,
                EarlierPrice {
                    unit_price: row.try_get(1)?,
                    unit: row.try_get(2)?,
                    currency_code: row.try_get(3)?,
                    minor_units: crate::money::DEFAULT_MINOR_UNITS,
                    supplier_name: String::new(),
                    same_supplier: true,
                },
            );
        }
    }
    let rows = client
        .query(
            EARLIER_SQL,
            &[&tenant, &company, &keys, &order_id, &supplier_id],
        )
        .await?;
    for row in &rows {
        let item: String = row.try_get(0)?;
        remember(
            &mut map,
            item,
            EarlierPrice {
                unit_price: row.try_get(1)?,
                unit: row.try_get(2)?,
                currency_code: row.try_get(3)?,
                minor_units: crate::money::DEFAULT_MINOR_UNITS,
                supplier_name: row.try_get(4)?,
                same_supplier: row.try_get(5)?,
            },
        );
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn agreement(
        id: i64,
        item: &str,
        currency: &str,
        min: &str,
        price: &str,
        on: &str,
    ) -> PriceAgreement {
        PriceAgreement {
            id,
            supplier_id: 1,
            external_item_ref: item.into(),
            currency_code: currency.into(),
            min_quantity: Decimal::from_str_exact(min).unwrap(),
            max_quantity: None,
            unit_price: Decimal::from_str_exact(price).unwrap(),
            effective_on: on.into(),
            effective_until: None,
            active: true,
            inserted_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            company_id: 1,
        }
    }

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

    #[test]
    fn a_quantity_takes_the_highest_tier_and_keeps_the_last_name() {
        let agreements = vec![
            agreement(1, "BOLT", "USD", "0", "5.00", "2026-01-01"),
            agreement(2, "BOLT", "USD", "10", "4.00", "2026-01-01"),
        ];
        let recent = vec![recent("bolt", "Hex bolt", "kg", "9.00", "USD")];
        let usual = usual_item(
            " BOLT ",
            Some(Decimal::from(10)),
            Some("USD"),
            true,
            "2026-06-01",
            &agreements,
            &recent,
        )
        .unwrap();
        assert_eq!(usual.description, "Hex bolt");
        assert_eq!(usual.unit, "kg");
        assert_eq!(usual.unit_price, Some(Decimal::from(4)));
        assert_eq!(usual.currency_code.as_deref(), Some("USD"));
    }

    #[test]
    fn no_quantity_uses_the_shelf_price() {
        let agreements = vec![
            agreement(1, "BOLT", "USD", "0", "5.00", "2026-01-01"),
            agreement(2, "BOLT", "USD", "10", "4.00", "2026-01-01"),
        ];
        let usual = usual_item(
            "BOLT",
            None,
            Some("USD"),
            false,
            "2026-06-01",
            &agreements,
            &[],
        )
        .unwrap();
        assert_eq!(usual.unit_price, Some(Decimal::from(5)));
        assert!(usual.description.is_empty());
    }

    #[test]
    fn a_locked_currency_does_not_take_another_currency_price() {
        let agreements = vec![agreement(1, "BOLT", "USD", "0", "5.00", "2026-01-01")];
        let recent = vec![recent("BOLT", "Hex bolt", "kg", "5.00", "USD")];
        let usual = usual_item(
            "BOLT",
            Some(Decimal::from(1)),
            Some("EUR"),
            false,
            "2026-06-01",
            &agreements,
            &recent,
        )
        .unwrap();
        assert_eq!(usual.description, "Hex bolt");
        assert_eq!(usual.unit, "kg");
        assert_eq!(usual.unit_price, None);
        assert_eq!(usual.currency_code, None);
    }

    #[test]
    fn an_open_currency_uses_the_last_buy_when_nothing_is_agreed() {
        let recent = vec![recent("BOLT", "Hex bolt", "kg", "6.50", "eur")];
        let usual = usual_item("BOLT", None, None, true, "2026-06-01", &[], &recent).unwrap();
        assert_eq!(
            usual.unit_price,
            Some(Decimal::from_str_exact("6.50").unwrap())
        );
        assert_eq!(usual.currency_code.as_deref(), Some("EUR"));
    }

    #[test]
    fn unicode_item_references_match_agreements_case_insensitively() {
        let agreements = vec![agreement(1, "ÉCROU-10", "EUR", "0", "3.25", "2026-01-01")];
        assert!(matching_agreement(
            &agreements,
            "EUR",
            "écrou-10",
            Decimal::from(2),
            "2026-06-01",
        )
        .is_some());
        assert!(shelf_agreement(&agreements, "EUR", "écrou-10", "2026-06-01").is_some());
        let usual = usual_item(
            "écrou-10",
            None,
            Some("EUR"),
            false,
            "2026-06-01",
            &agreements,
            &[],
        )
        .unwrap();
        assert_eq!(
            usual.unit_price,
            Some(Decimal::from_str_exact("3.25").unwrap())
        );
    }
}
