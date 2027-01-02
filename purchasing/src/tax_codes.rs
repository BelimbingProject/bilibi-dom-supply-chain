//! Tax codes: Bilimbi's `TaxCode` changeset rules and the table's SQL. A
//! company's tax codes are its configuration; an order line snapshots the
//! rate it was priced with, so a later rate change leaves posted orders as
//! they were. Private to the facade.
use crate::validate::{required_text, Checks, BLANK, INVALID, TAKEN};
use crate::{FieldError, NewTaxCode, Outcome, Refusal, TaxCode, TaxCodeChanges};
use bilibi_database::{Change, MutationTransaction, Result};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

const COLUMNS: &str = "id,code,name,rate,active,company_id";

fn from_row(row: &Row) -> Result<TaxCode> {
    Ok(TaxCode {
        id: row.try_get(0)?,
        code: row.try_get(1)?,
        name: row.try_get(2)?,
        rate: row.try_get(3)?,
        active: row.try_get(4)?,
        company_id: row.try_get(5)?,
    })
}

pub(crate) fn to_json(tax_code: &TaxCode) -> Value {
    json!({
        "id": tax_code.id, "code": tax_code.code, "name": tax_code.name,
        "rate": tax_code.rate.to_string(), "active": tax_code.active,
    })
}

fn browse_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "name" => "t.name",
        "rate" => "t.rate",
        "state" => "CASE WHEN t.active THEN 0 ELSE 1 END",
        _ => "t.code",
    };
    crate::browse::order_sql(expr, browse.descending, "t.code, t.id")
}

/// One page of tax codes matching code or name, plus the count of every
/// match. Inactive tax codes are included.
pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<TaxCode>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let from = r#"FROM supply_chain_purchasing_tax_codes t
        LEFT JOIN companies c ON c.tenant_id=t.tenant_id AND c.id=t.company_id
        WHERE t.tenant_id=$1 AND t.company_id = ANY($2) AND t.company_id > 0
          AND ($3::text IS NULL OR t.name ILIKE $3 ESCAPE '\'
               OR t.code ILIKE $3 ESCAPE '\')"#;
    let total: i64 = client
        .query_one(
            &format!("SELECT COUNT(*)::bigint {from}"),
            &[&tenant, &companies, &pattern],
        )
        .await?
        .get(0);
    let rows = client
        .query(
            &format!(
                "SELECT {} {from} ORDER BY {} LIMIT $4 OFFSET $5",
                crate::browse::qualify(COLUMNS, "t"),
                browse_sort(browse)
            ),
            &[&tenant, &companies, &pattern, &limit, &offset],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::ListPage { rows, total })
}

pub(crate) async fn list(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    active_only: bool,
) -> Result<Vec<TaxCode>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM supply_chain_purchasing_tax_codes WHERE tenant_id=$1 AND company_id=$2{} ORDER BY code",
        if active_only { " AND active" } else { "" }
    );
    client
        .query(&sql, &[&tenant, &company_id])
        .await?
        .iter()
        .map(from_row)
        .collect()
}

/// Tax codes in every positive `companies` id. An empty slice reads nothing.
/// Company 0 is never queried.
pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    active_only: bool,
) -> Result<Vec<TaxCode>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let sql = format!(
        "SELECT {COLUMNS} FROM supply_chain_purchasing_tax_codes \
         WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0{} ORDER BY code",
        if active_only { " AND active" } else { "" }
    );
    client
        .query(&sql, &[&tenant, &companies])
        .await?
        .iter()
        .map(from_row)
        .collect()
}

/// The current rates of the active tax codes named by `ids` in one company.
/// Ids that do not exist or are inactive are absent. An empty slice reads
/// nothing.
pub(crate) async fn active_rates(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    ids: &[i64],
) -> Result<HashMap<i64, Decimal>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = client
        .query(
            "SELECT id, rate FROM supply_chain_purchasing_tax_codes \
             WHERE tenant_id=$1 AND company_id=$2 AND active AND id = ANY($3)",
            &[&tenant, &company_id, &ids],
        )
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect()
}

/// A percentage from 0 to 100 with up to four decimal places, refused rather
/// than rounded when finer (`validate_number` and `validate_scale` in the source).
fn rate(value: &str) -> std::result::Result<Decimal, FieldError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(FieldError::new("rate", BLANK));
    }
    let rate = Decimal::from_str_exact(value).map_err(|_| FieldError::new("rate", INVALID))?;
    if rate < Decimal::ZERO {
        return Err(FieldError::new("rate", "cannot be negative"));
    }
    if rate > Decimal::ONE_HUNDRED {
        return Err(FieldError::new("rate", "cannot be more than 100"));
    }
    if rate.round_dp(4) != rate {
        return Err(FieldError::new("rate", "can have at most 4 decimal places"));
    }
    Ok(rate)
}

#[derive(Default)]
pub(crate) struct Valid {
    code: String,
    name: String,
    rate: Decimal,
}

fn validate(input: &NewTaxCode) -> std::result::Result<Valid, Vec<FieldError>> {
    let mut checks = Checks::default();
    let valid = Valid {
        code: checks.take(required_text("code", &input.code, 20)),
        name: checks.take(required_text("name", &input.name, 120)),
        rate: checks.take(rate(&input.rate)),
    };
    checks.finish().map(|()| valid)
}

async fn code_taken(
    client: &(impl GenericClient + Sync),
    company_id: i64,
    code: &str,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM supply_chain_purchasing_tax_codes WHERE company_id=$1 AND code=$2",
            &[&company_id, &code],
        )
        .await?
        .is_some())
}

pub(crate) async fn prepare_create(
    client: &(impl GenericClient + Sync),
    company_id: i64,
    input: &NewTaxCode,
) -> Result<std::result::Result<Valid, Refusal>> {
    let valid = match validate(input) {
        Ok(valid) => valid,
        Err(errors) => return Ok(Err(Refusal::Invalid(errors))),
    };
    if code_taken(client, company_id, &valid.code).await? {
        return Ok(Err(Refusal::Invalid(vec![FieldError::new("code", TAKEN)])));
    }
    Ok(Ok(valid))
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    input: &NewTaxCode,
) -> Result<Outcome<TaxCode>> {
    let valid = match prepare_create(tx.sql(), company_id, input).await? {
        Ok(valid) => valid,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let active = input.active;
    let created = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_purchasing_tax_codes(tenant_id,company_id,code,name,rate,active,inserted_at,updated_at) \
                             VALUES($1,$2,$3,$4,$5,$6,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING {COLUMNS}"
                        ),
                        &[&tenant, &company_id, &valid.code, &valid.name, &valid.rate, &active],
                    )
                    .await?;
                let created = from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.tax_code".into(),
                    id: created.id,
                    old: json!({}),
                    new: to_json(&created),
                };
                Ok((created, vec![change]))
            })
        })
        .await?;
    Ok(Outcome::Saved(created))
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    tax_code_id: i64,
) -> Result<Option<TaxCode>> {
    client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM supply_chain_purchasing_tax_codes WHERE tenant_id=$1 AND company_id=$2 AND id=$3"),
            &[&tenant, &company_id, &tax_code_id],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

pub(crate) async fn prepare_update(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    tax_code_id: i64,
    changes: &TaxCodeChanges,
) -> Result<std::result::Result<(TaxCode, TaxCode), Refusal>> {
    let Some(current) = get(client, tenant, company_id, tax_code_id).await? else {
        return Ok(Err(Refusal::TaxCodeNotFound));
    };
    // A page drawn before someone else's change: write nothing and say so.
    if changes
        .expected_active
        .is_some_and(|shown| shown != current.active)
    {
        let already = Refusal::already("Tax code", &current.code, current.active);
        return Ok(Err(already));
    }
    let mut checks = Checks::default();
    let mut next = current.clone();
    if let Some(name) = &changes.name {
        next.name = checks.take(required_text("name", name, 120));
    }
    if let Some(value) = &changes.rate {
        next.rate = checks.take(rate(value));
    }
    if let Some(active) = changes.active {
        next.active = active;
    }
    if let Err(errors) = checks.finish() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    Ok(Ok((current, next)))
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    tax_code_id: i64,
    changes: &TaxCodeChanges,
) -> Result<Outcome<TaxCode>> {
    let (current, next) =
        match prepare_update(tx.sql(), tenant, company_id, tax_code_id, changes).await? {
            Ok(pair) => pair,
            Err(refusal) => return Ok(Outcome::Refused(refusal)),
        };
    let updated = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_purchasing_tax_codes SET name=$3,rate=$4,active=$5,updated_at=now() AT TIME ZONE 'UTC' \
                             WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                        ),
                        &[&company_id, &current.id, &next.name, &next.rate, &next.active],
                    )
                    .await?;
                let updated = from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.tax_code".into(),
                    id: updated.id,
                    old: to_json(&current),
                    new: to_json(&updated),
                };
                Ok((updated, vec![change]))
            })
        })
        .await?;
    Ok(Outcome::Saved(updated))
}
