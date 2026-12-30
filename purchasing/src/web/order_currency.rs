//! Default order currency resolution shared by New purchase order and Create
//! order from an approved purchase request.
use crate::Supplier;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use std::collections::HashMap;

/// The company and supplier a filled currency belongs to, and that currency.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CurrencyFill {
    pub(super) company_id: i64,
    pub(super) supplier_id: i64,
    pub(super) suggested: String,
}

/// The supplier's own currency when that company recorded one, otherwise
/// the buying company's.
pub(super) async fn suggest(
    db: &Db,
    scope: &Scope,
    suppliers: &[Supplier],
    company_id: i64,
    supplier_id: Option<i64>,
) -> Result<CurrencyFill> {
    let supplier_code = match supplier_id {
        Some(id) => supplier_currency(db, scope, suppliers, company_id, id).await?,
        None => None,
    };
    let company_code =
        crate::request_approval::base_currency(&**db.get().await?, scope, company_id)
            .await?
            .map(|currency| currency.code)
            .unwrap_or_default();
    Ok(CurrencyFill {
        company_id,
        supplier_id: supplier_id.unwrap_or(0),
        suggested: supplier_code.unwrap_or(company_code),
    })
}

/// The currency recorded on the supplier's company. A supplier with no
/// linked company, or none of its own, has none.
async fn supplier_currency(
    db: &Db,
    scope: &Scope,
    suppliers: &[Supplier],
    company_id: i64,
    supplier_id: i64,
) -> Result<Option<String>> {
    let Some(party_id) = suppliers.iter().find_map(|supplier| {
        (supplier.id == supplier_id
            && supplier.company_id == company_id
            && supplier.party_kind.as_deref() == Some("company"))
        .then_some(supplier.party_id)
        .flatten()
        .filter(|id| *id > 0)
    }) else {
        return Ok(None);
    };
    let org = bilibi_party_ids::OrganisationId::new(party_id).map_err(|_| Error::Invalid)?;
    match crate::request_approval::currencies()?
        .own_base(&**db.get().await?, scope, org)
        .await
    {
        Ok(currency) => Ok(currency.map(|currency| currency.code)),
        Err(Error::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// `Some` when the form should take `next`. A currency the buyer changed stays
/// put until the company or supplier changes, and stays when the next choice
/// suggests nothing. When the field still holds what was auto-filled and the
/// next choice suggests nothing, `Some("")` clears it.
pub(super) fn fill_order_currency(
    current: &str,
    previous: &CurrencyFill,
    next: &CurrencyFill,
) -> Option<String> {
    let current = current.trim();
    let previous_suggested = previous.suggested.trim();
    let suggested = next.suggested.trim();
    let same = previous.company_id == next.company_id && previous.supplier_id == next.supplier_id;
    let still_default = current.is_empty()
        || (!previous_suggested.is_empty() && current.eq_ignore_ascii_case(previous_suggested));
    if (same || suggested.is_empty()) && !still_default {
        return None;
    }
    if current.eq_ignore_ascii_case(suggested) {
        return None;
    }
    Some(suggested.to_owned())
}

pub(super) fn apply_form(
    form: &mut HashMap<String, String>,
    key: &str,
    previous: &mut CurrencyFill,
    next: CurrencyFill,
) {
    let current = form.get(key).map_or("", String::as_str);
    if let Some(code) = fill_order_currency(current, previous, &next) {
        form.insert(key.to_owned(), code);
    }
    *previous = next;
}

#[cfg(test)]
mod tests {
    use super::{fill_order_currency, CurrencyFill};

    fn fill(company: i64, supplier: i64, suggested: &str) -> CurrencyFill {
        CurrencyFill {
            company_id: company,
            supplier_id: supplier,
            suggested: suggested.to_owned(),
        }
    }

    #[test]
    fn a_new_order_takes_the_company_currency() {
        let next = fill(4, 0, "MYR");
        assert_eq!(
            fill_order_currency("", &CurrencyFill::default(), &next).as_deref(),
            Some("MYR")
        );
    }

    #[test]
    fn a_supplier_currency_replaces_the_company_currency() {
        let previous = fill(4, 0, "MYR");
        let next = fill(4, 9, "EUR");
        assert_eq!(
            fill_order_currency("MYR", &previous, &next).as_deref(),
            Some("EUR")
        );
    }

    #[test]
    fn a_supplier_without_one_keeps_the_company_currency() {
        let previous = fill(4, 8, "EUR");
        let next = fill(4, 9, "MYR");
        assert_eq!(
            fill_order_currency("EUR", &previous, &next).as_deref(),
            Some("MYR")
        );
    }

    #[test]
    fn a_changed_currency_stays_until_the_supplier_changes() {
        let previous = fill(4, 9, "EUR");
        assert_eq!(fill_order_currency("USD", &previous, &previous), None);
        let next = fill(4, 10, "JPY");
        assert_eq!(
            fill_order_currency("USD", &previous, &next).as_deref(),
            Some("JPY")
        );
    }

    #[test]
    fn an_autofilled_currency_clears_when_the_next_supplier_has_none() {
        let previous = fill(4, 8, "EUR");
        let next = fill(4, 9, "");
        assert_eq!(
            fill_order_currency("EUR", &previous, &next).as_deref(),
            Some("")
        );
    }

    #[test]
    fn an_autofilled_currency_clears_when_the_next_company_has_none() {
        let previous = fill(4, 0, "MYR");
        let next = fill(5, 0, "");
        assert_eq!(
            fill_order_currency("MYR", &previous, &next).as_deref(),
            Some("")
        );
    }

    #[test]
    fn a_chosen_currency_stays_when_the_next_choice_has_none() {
        let previous = fill(4, 8, "EUR");
        assert_eq!(fill_order_currency("USD", &previous, &fill(4, 9, "")), None);
        assert_eq!(
            fill_order_currency("USD", &fill(4, 0, "MYR"), &fill(5, 0, "")),
            None
        );
        assert_eq!(
            fill_order_currency("USD", &fill(4, 0, ""), &fill(4, 9, "")),
            None
        );
    }

    #[test]
    fn an_empty_field_with_no_suggestion_changes_nothing() {
        assert_eq!(
            fill_order_currency("", &fill(4, 0, ""), &fill(5, 0, "")),
            None
        );
    }
}
