//! Price agreements with a maximum quantity and the paged list: the ceiling is
//! exclusive and honoured by price lookup, an agreement without one behaves as
//! before, an invalid ceiling is refused, 1 to 100 and 100 upward do not
//! overlap, tiers with different minimums pick the highest that applies, and
//! paging reads every row once past the 500-row page limit, for the right
//! company and callers with view capability only.
use crate::{COMPANY, OTHER_COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, NewPriceAgreement, NewSupplier, Outcome, PriceAgreement,
    PriceAgreementChanges, Purchasing, Refusal, SERVICE,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use std::collections::HashSet;

fn check(holds: bool, label: &str) -> Result<()> {
    if holds {
        Ok(())
    } else {
        eprintln!("price limit proof: {label}");
        Err(Error::Internal)
    }
}

pub(super) fn tier(
    supplier_id: i64,
    item: &str,
    min: &str,
    max: &str,
    price: &str,
) -> NewPriceAgreement {
    NewPriceAgreement {
        supplier_id: Some(supplier_id),
        external_item_ref: item.into(),
        currency_code: "MYR".into(),
        min_quantity: min.into(),
        max_quantity: max.into(),
        unit_price: price.into(),
        effective_on: "2026-01-01".into(),
        active: true,
        ..NewPriceAgreement::default()
    }
}

fn saved(outcome: Outcome<PriceAgreement>, label: &str) -> Result<PriceAgreement> {
    match outcome {
        Outcome::Saved(row) => Ok(row),
        other => {
            eprintln!("price limit proof: {label}: not saved ({other:?})");
            Err(Error::Internal)
        }
    }
}

fn refused(outcome: &Outcome<PriceAgreement>, field: &str, label: &str) -> Result<()> {
    match outcome {
        Outcome::Refused(refusal) => {
            println!("{label}: refused ({})", refusal.text());
            check(refusal.text().contains(field) || field.is_empty(), label)
        }
        _ => check(false, label),
    }
}

async fn supplier(
    purchasing: &Purchasing,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    code: &str,
) -> Result<i64> {
    match purchasing
        .create_supplier(
            db,
            scope,
            company,
            &NewSupplier {
                code: code.into(),
                name: code.into(),
                ..NewSupplier::default()
            },
        )
        .await?
    {
        Outcome::Saved(supplier) => Ok(supplier.id),
        _ => Err(Error::Internal),
    }
}

async fn quote(
    purchasing: &Purchasing,
    db: &Db,
    scope: &Scope,
    supplier_id: i64,
    item: &str,
    quantity: i64,
) -> Result<Option<Decimal>> {
    Ok(purchasing
        .quote_price(
            db,
            scope,
            COMPANY,
            supplier_id,
            "MYR",
            item,
            Decimal::new(quantity, 0),
            Some("2026-06-01"),
        )
        .await?
        .map_err(|_| Error::Internal)?
        .map(|quote| quote.unit_price))
}

pub async fn run(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    viewer: &Scope,
    client: &tokio_postgres::Client,
) -> Result<()> {
    let purchasing = &*services.get::<Purchasing>(SERVICE)?;
    let sup = supplier(purchasing, db, manager, COMPANY, "TIER-CO").await?;
    let other = supplier(purchasing, db, manager, OTHER_COMPANY, "TIER-CO-2").await?;
    let d = Decimal::new;

    // A tier from 10 up to, not including, 100; a capped tier is no longer a
    // price for every larger quantity.
    saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "CAP", "10", "100", "5"))
            .await?,
        "capped tier",
    )?;
    check(
        quote(purchasing, db, manager, sup, "CAP", 9)
            .await?
            .is_none(),
        "below the minimum",
    )?;
    check(
        quote(purchasing, db, manager, sup, "CAP", 10).await? == Some(d(5, 0)),
        "at the minimum",
    )?;
    check(
        quote(purchasing, db, manager, sup, "CAP", 99).await? == Some(d(5, 0)),
        "below the ceiling",
    )?;
    check(
        quote(purchasing, db, manager, sup, "CAP", 100)
            .await?
            .is_none(),
        "at the ceiling",
    )?;
    check(
        quote(purchasing, db, manager, sup, "CAP", 500)
            .await?
            .is_none(),
        "above the ceiling",
    )?;

    // No ceiling keeps today's behaviour.
    let open = saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "OPEN", "0", "", "7"))
            .await?,
        "open tier",
    )?;
    check(
        open.max_quantity.is_none(),
        "an omitted ceiling is stored as none",
    )?;
    check(
        quote(purchasing, db, manager, sup, "OPEN", 1_000_000).await? == Some(d(7, 0)),
        "no ceiling applies to any quantity",
    )?;

    // Invalid ceilings.
    for (max, label) in [
        ("10", "ceiling equal to the minimum"),
        ("5", "ceiling below the minimum"),
        ("x", "ceiling not a number"),
    ] {
        refused(
            &purchasing
                .create_price_agreement(db, manager, COMPANY, &tier(sup, "BAD", "10", max, "1"))
                .await?,
            "Below quantity",
            label,
        )?;
    }
    refused(
        &purchasing
            .update_price_agreement(
                db,
                manager,
                COMPANY,
                open.id,
                &PriceAgreementChanges {
                    min_quantity: Some("50".into()),
                    max_quantity: Some("40".into()),
                    ..PriceAgreementChanges::default()
                },
            )
            .await?,
        "Below quantity",
        "update with a ceiling below the new minimum",
    )?;
    refused(
        &purchasing
            .update_price_agreement(
                db,
                manager,
                COMPANY,
                open.id,
                &PriceAgreementChanges {
                    max_quantity: Some("0".into()),
                    ..PriceAgreementChanges::default()
                },
            )
            .await?,
        "Below quantity",
        "update with a ceiling at the stored minimum",
    )?;
    // A stored ceiling is kept when an update omits it, and removed by a blank.
    let capped = saved(
        purchasing
            .update_price_agreement(
                db,
                manager,
                COMPANY,
                open.id,
                &PriceAgreementChanges {
                    max_quantity: Some("20".into()),
                    ..PriceAgreementChanges::default()
                },
            )
            .await?,
        "set a ceiling",
    )?;
    check(
        capped.max_quantity == Some(d(20, 0)),
        "update sets the ceiling",
    )?;
    let kept = saved(
        purchasing
            .update_price_agreement(
                db,
                manager,
                COMPANY,
                open.id,
                &PriceAgreementChanges {
                    unit_price: Some("8".into()),
                    ..PriceAgreementChanges::default()
                },
            )
            .await?,
        "unrelated update",
    )?;
    check(
        kept.max_quantity == Some(d(20, 0)),
        "an omitted ceiling is kept",
    )?;
    let cleared = saved(
        purchasing
            .update_price_agreement(
                db,
                manager,
                COMPANY,
                open.id,
                &PriceAgreementChanges {
                    max_quantity: Some(String::new()),
                    ..PriceAgreementChanges::default()
                },
            )
            .await?,
        "clear the ceiling",
    )?;
    check(cleared.max_quantity.is_none(), "a blank ceiling removes it")?;

    // Tiers that only touch do not overlap; the same minimum does.
    saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "EDGE", "1", "100", "9"))
            .await?,
        "1 to 100",
    )?;
    saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "EDGE", "100", "", "8"))
            .await?,
        "100 upward",
    )?;
    check(
        quote(purchasing, db, manager, sup, "EDGE", 99).await? == Some(d(9, 0)),
        "99 takes the lower tier",
    )?;
    check(
        quote(purchasing, db, manager, sup, "EDGE", 100).await? == Some(d(8, 0)),
        "100 takes the upper tier",
    )?;
    refused(
        &purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "EDGE", "1", "", "1"))
            .await?,
        "overlaps",
        "same minimum as 1 to 100",
    )?;
    saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "EDGE", "200", "300", "7"))
            .await?,
        "a separate capped range",
    )?;

    // Different minimums are tiers; the highest minimum that applies wins.
    saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "NEST", "1", "", "6"))
            .await?,
        "1 upward",
    )?;
    saved(
        purchasing
            .create_price_agreement(db, manager, COMPANY, &tier(sup, "NEST", "50", "150", "4"))
            .await?,
        "50 to 150",
    )?;
    check(
        quote(purchasing, db, manager, sup, "NEST", 60).await? == Some(d(4, 0)),
        "60 takes the 50 tier",
    )?;
    check(
        quote(purchasing, db, manager, sup, "NEST", 150).await? == Some(d(6, 0)),
        "the ceiling falls to the next tier",
    )?;
    check(
        quote(purchasing, db, manager, sup, "NEST", 200).await? == Some(d(6, 0)),
        "200 takes the 1 tier",
    )?;

    // Paging: rows of another company and supplier never appear; the
    // facade's first-page call is unchanged.
    saved(
        purchasing
            .create_price_agreement(
                db,
                manager,
                OTHER_COMPANY,
                &tier(other, "FOREIGN", "0", "", "3"),
            )
            .await?,
        "other company's row",
    )?;
    let first = purchasing
        .list_price_agreements(db, manager, COMPANY, Some(sup), 0)
        .await?;
    let paged_first = purchasing
        .list_price_agreements_after(db, manager, COMPANY, Some(sup), None, 100)
        .await?;
    check(
        first
            .iter()
            .map(|row| row.id)
            .eq(paged_first.iter().map(|row| row.id)),
        "the first page matches the plain list",
    )?;
    // 1,100 synthetic rows for one supplier, past the 500-row page limit.
    client
        .execute(
            "INSERT INTO supply_chain_purchasing_price_agreements \
             (tenant_id,company_id,supplier_id,external_item_ref,currency_code,min_quantity,unit_price,effective_on,active,inserted_at,updated_at) \
             SELECT $1,$2,$3,'BULK-'||lpad(g::text,5,'0'),'MYR',(g%3),1,DATE '2026-01-01',true,now(),now() \
             FROM generate_series(1,1100) g",
            &[&TENANT, &COMPANY, &sup],
        )
        .await?;
    let total: i64 = client
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_price_agreements WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3",
            &[&TENANT, &COMPANY, &sup],
        )
        .await?
        .get(0);
    for (size, expect_pages) in [(500_i64, 3_usize), (7, 0)] {
        let mut seen = HashSet::new();
        let mut after = None;
        let mut pages = 0;
        let mut previous: Option<(String, String, Decimal)> = None;
        loop {
            let page = purchasing
                .list_price_agreements_after(db, manager, COMPANY, Some(sup), after, size)
                .await?;
            for row in &page {
                check(seen.insert(row.id), "a row appears on one page only")?;
                check(
                    row.company_id == COMPANY && row.supplier_id == sup,
                    "only this company and supplier",
                )?;
                let key = (
                    row.external_item_ref.clone(),
                    row.currency_code.clone(),
                    row.min_quantity,
                );
                check(
                    previous.as_ref().is_none_or(|p| *p <= key),
                    "pages keep the list order",
                )?;
                previous = Some(key);
            }
            pages += 1;
            after = page.last().map(|row| row.id);
            if (page.len() as i64) < size || pages > 400 {
                break;
            }
        }
        check(seen.len() as i64 == total, "paging reads every row once")?;
        if expect_pages > 0 {
            check(
                pages == expect_pages + 1 || pages == expect_pages,
                "pages of 500 cover 1,100+ rows",
            )?;
        }
        println!("paged {} rows in {pages} pages of {size}", seen.len());
    }
    check(
        matches!(
            purchasing
                .list_price_agreements_after(db, manager, COMPANY, Some(sup), Some(i64::MAX), 10)
                .await,
            Err(Error::NotFound)
        ),
        "an unknown cursor is not found",
    )?;
    let second_sup = supplier(purchasing, db, manager, COMPANY, "TIER-CO-B").await?;
    for (effective_on, label) in [
        ("2025-12-01", "tie older effective date"),
        ("2025-12-01", "tie same effective date"),
        ("2026-01-01", "tie same date as active"),
    ] {
        let mut input = tier(second_sup, "TIE", "1", "", "11");
        input.effective_on = effective_on.into();
        input.active = false;
        saved(
            purchasing
                .create_price_agreement(db, manager, COMPANY, &input)
                .await?,
            label,
        )?;
    }
    let second_first = saved(
        purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &tier(second_sup, "TIE", "1", "", "10"),
            )
            .await?,
        "second supplier row",
    )?;
    let sup_first = first.first().map(|row| row.id).ok_or(Error::Internal)?;
    check(
        matches!(
            purchasing
                .list_price_agreements_after(
                    db,
                    manager,
                    COMPANY,
                    Some(second_sup),
                    Some(sup_first),
                    10
                )
                .await,
            Err(Error::NotFound)
        ),
        "another supplier's earlier row is not a cursor here",
    )?;
    check(
        matches!(
            purchasing
                .list_price_agreements_after(
                    db,
                    manager,
                    COMPANY,
                    Some(sup),
                    Some(second_first.id),
                    10
                )
                .await,
            Err(Error::NotFound)
        ),
        "another supplier's later row is not a cursor here",
    )?;
    let mut tie_seen = Vec::new();
    let mut tie_after = None;
    loop {
        let page = purchasing
            .list_price_agreements_after(db, manager, COMPANY, Some(second_sup), tie_after, 1)
            .await?;
        if page.is_empty() {
            break;
        }
        tie_after = page.last().map(|row| row.id);
        tie_seen.extend(page);
        if tie_seen.len() > 10 {
            break;
        }
    }
    check(
        tie_seen.len() == 4
            && tie_seen.windows(2).all(|pair| {
                (pair[0].effective_on.as_str(), std::cmp::Reverse(pair[0].id))
                    > (pair[1].effective_on.as_str(), std::cmp::Reverse(pair[1].id))
            }),
        "paging across date and id ties keeps every row in order",
    )?;
    let company_total: i64 = client
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_price_agreements WHERE tenant_id=$1 AND company_id=$2",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    let mut company_seen = HashSet::new();
    let mut company_after = None;
    let mut company_pages = 0;
    loop {
        let page = purchasing
            .list_price_agreements_after(db, manager, COMPANY, None, company_after, 500)
            .await?;
        for row in &page {
            check(
                company_seen.insert(row.id),
                "unfiltered page reads each row once",
            )?;
            check(
                row.company_id == COMPANY,
                "unfiltered page stays in company",
            )?;
        }
        company_pages += 1;
        company_after = page.last().map(|row| row.id);
        if page.len() < 500 || company_pages > 20 {
            break;
        }
    }
    check(
        company_seen.len() as i64 == company_total,
        "unfiltered paging covers all suppliers in the company",
    )?;
    let foreign = purchasing
        .list_price_agreements(db, manager, OTHER_COMPANY, Some(other), 0)
        .await?
        .first()
        .map(|row| row.id)
        .ok_or(Error::Internal)?;
    check(
        matches!(
            purchasing
                .list_price_agreements_after(db, manager, COMPANY, None, Some(foreign), 10)
                .await,
            Err(Error::NotFound)
        ),
        "another company's row is not a cursor here",
    )?;
    check(
        purchasing
            .list_price_agreements_after(db, viewer, COMPANY, Some(sup), None, 10)
            .await
            .is_err(),
        "a user without view capability is refused",
    )?;

    // Case-insensitive & trimmed item reference matching, overlap prevention,
    // and actionable error when a blank order-line unit price has no match.
    let ci_sup = supplier(purchasing, db, manager, COMPANY, "CI-PRICE-CO").await?;
    let bolt = saved(
        purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &tier(ci_sup, "BOLT-M8", "1", "100", "12.50"),
            )
            .await?,
        "uppercase BOLT-M8 agreement",
    )?;
    check(
        quote(purchasing, db, manager, ci_sup, "bolt-m8", 10).await? == Some(d(1250, 2)),
        "lowercase bolt-m8 matches BOLT-M8",
    )?;
    check(
        quote(purchasing, db, manager, ci_sup, "  Bolt-M8  ", 10).await? == Some(d(1250, 2)),
        "trimmed mixed-case Bolt-M8 matches BOLT-M8",
    )?;
    refused(
        &purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &tier(ci_sup, "bolt-m8", "1", "", "11"),
            )
            .await?,
        "overlaps",
        "lowercase bolt-m8 overlaps BOLT-M8",
    )?;
    refused(
        &purchasing
            .create_price_agreement(
                db,
                manager,
                COMPANY,
                &tier(ci_sup, "  Bolt-M8 ", "1", "", "11"),
            )
            .await?,
        "overlaps",
        "trimmed mixed-case Bolt-M8 overlaps BOLT-M8",
    )?;
    match purchasing
        .create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                supplier_id: Some(ci_sup),
                currency_code: "MYR".into(),
                lines: vec![NewOrderLine {
                    description: "M8 bolt".into(),
                    external_item_ref: "bolt-m8".into(),
                    quantity: "10".into(),
                    unit: "pcs".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?
    {
        Outcome::Saved(order) => {
            let line = order.lines.first().ok_or(Error::Internal)?;
            check(
                line.unit_price == d(1250, 2) && line.price_agreement_id == Some(bolt.id),
                "blank order-line price resolves lowercase bolt-m8 from BOLT-M8 agreement",
            )?;
        }
        other => {
            eprintln!("price limit proof: lowercase bolt-m8 order not saved ({other:?})");
            return Err(Error::Internal);
        }
    }
    let expected_no_match =
        "No active price agreement matched this supplier, currency, item reference, and quantity; enter a unit price.";
    match purchasing
        .create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                supplier_id: Some(ci_sup),
                currency_code: "MYR".into(),
                lines: vec![NewOrderLine {
                    description: "Unmatched item".into(),
                    external_item_ref: "NO-SUCH-PART".into(),
                    quantity: "10".into(),
                    unit: "pcs".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?
    {
        Outcome::Refused(refusal @ Refusal::Invalid(_)) => {
            let text = refusal.text();
            check(
                text.contains(expected_no_match) && !text.ends_with(".."),
                "blank unit_price with unmatched item ref emits actionable error",
            )?;
        }
        other => {
            eprintln!("price limit proof: unmatched item ref not refused ({other:?})");
            return Err(Error::Internal);
        }
    }
    Ok(())
}
