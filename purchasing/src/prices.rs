//! Supplier price agreements: one effective-dated unit price for a supplier,
//! item reference, currency and minimum quantity, optionally capped by an
//! exclusive maximum quantity. The company lock keeps two
//! active agreements for that break from overlapping. An inactive agreement
//! does not block a replacement. Agreements with different minimum quantities
//! are tiers, capped or not: the highest minimum that applies wins. A blank
//! order-line price looks an active agreement up; a typed price is kept as given.
use crate::orders::currency_code;
use crate::validate::{date, decimal, optional_text, required_text, Checks, BLANK, INVALID};
use crate::{
    authorize, finish, FieldError, Outcome, Purchasing, Refusal, CONFIGURE, DEFAULT_LIMIT,
    MAX_LIMIT, VIEW,
};
use bilibi_database::{Change, Db, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::time::SystemTime;
use tokio_postgres::{GenericClient, Row};

const COLUMNS: &str = "id,supplier_id,external_item_ref,currency_code,min_quantity,unit_price,effective_on::text AS effective_on_text,effective_until::text AS effective_until_text,active,inserted_at,updated_at,company_id,max_quantity";

/// One supplier price agreement.
#[derive(Clone, Debug)]
pub struct PriceAgreement {
    pub id: i64,
    pub supplier_id: i64,
    pub external_item_ref: String,
    pub currency_code: String,
    pub min_quantity: Decimal,
    /// Exclusive ceiling: the price applies below this quantity. None means no ceiling.
    pub max_quantity: Option<Decimal>,
    pub unit_price: Decimal,
    pub effective_on: String,
    pub effective_until: Option<String>,
    pub active: bool,
    pub inserted_at: SystemTime,
    pub updated_at: SystemTime,
    /// Operating company that owns this agreement. Never 0.
    pub company_id: i64,
}

/// An agreement as a form submits it.
#[derive(Clone, Debug, Default)]
pub struct NewPriceAgreement {
    pub supplier_id: Option<i64>,
    pub external_item_ref: String,
    pub currency_code: String,
    pub min_quantity: String,
    /// Blank means no ceiling.
    pub max_quantity: String,
    pub unit_price: String,
    pub effective_on: String,
    pub effective_until: String,
    pub active: bool,
}

/// A change to an agreement. Supplier, item and currency stay as stored.
#[derive(Clone, Debug, Default)]
pub struct PriceAgreementChanges {
    pub min_quantity: Option<String>,
    /// Omit to keep the stored ceiling; a blank value removes it.
    pub max_quantity: Option<String>,
    pub unit_price: Option<String>,
    pub effective_on: Option<String>,
    pub effective_until: Option<String>,
    pub active: Option<bool>,
}

/// The unit price an order line takes from an agreement.
#[derive(Clone, Copy, Debug)]
pub struct PriceQuote {
    pub price_agreement_id: i64,
    pub unit_price: Decimal,
}

/// Facts a blank order-line price is looked up with. `on` absent means today (UTC).
#[derive(Clone, Copy)]
pub(crate) struct PriceAsk<'a> {
    pub supplier_id: i64,
    pub currency_code: &'a str,
    pub on: Option<&'a str>,
}

fn from_row(row: &Row) -> Result<PriceAgreement> {
    Ok(PriceAgreement {
        id: row.try_get(0)?,
        supplier_id: row.try_get(1)?,
        external_item_ref: row.try_get(2)?,
        currency_code: row.try_get(3)?,
        min_quantity: row.try_get(4)?,
        unit_price: row.try_get(5)?,
        effective_on: row.try_get(6)?,
        effective_until: row.try_get(7)?,
        active: row.try_get(8)?,
        inserted_at: row.try_get(9)?,
        updated_at: row.try_get(10)?,
        company_id: row.try_get(11)?,
        max_quantity: row.try_get(12)?,
    })
}

pub(crate) fn to_json(agreement: &PriceAgreement) -> serde_json::Value {
    json!({
        "id": agreement.id,
        "supplier_id": agreement.supplier_id,
        "external_item_ref": agreement.external_item_ref,
        "currency_code": agreement.currency_code,
        "min_quantity": agreement.min_quantity.to_string(),
        "max_quantity": agreement.max_quantity.map(|quantity| quantity.to_string()),
        "unit_price": agreement.unit_price.to_string(),
        "effective_on": agreement.effective_on,
        "effective_until": agreement.effective_until,
        "active": agreement.active,
    })
}

struct Valid {
    supplier_id: i64,
    external_item_ref: String,
    currency_code: String,
    min_quantity: Decimal,
    max_quantity: Option<Decimal>,
    unit_price: Decimal,
    effective_on: String,
    effective_until: Option<String>,
    active: bool,
}

fn money(field: &'static str, value: &str) -> std::result::Result<Decimal, FieldError> {
    let number = decimal(field, value, 4)?.ok_or_else(|| FieldError::new(field, BLANK))?;
    if number < Decimal::ZERO {
        return Err(FieldError::new(field, "must be greater than or equal to 0"));
    }
    if number >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new(field, "must be less than 1E+16"));
    }
    Ok(number)
}

/// A blank ceiling is none. A set one is a quantity above `min`.
fn ceiling(value: &str, min: Decimal) -> std::result::Result<Option<Decimal>, FieldError> {
    let Some(max) = decimal("max_quantity", value, 4)? else {
        return Ok(None);
    };
    if max >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new("max_quantity", "must be less than 1E+16"));
    }
    if max <= min {
        return Err(FieldError::new(
            "max_quantity",
            "must be greater than the minimum quantity",
        ));
    }
    Ok(Some(max))
}

fn validate_new(input: &NewPriceAgreement) -> std::result::Result<Valid, Vec<FieldError>> {
    let mut checks = Checks::default();
    let mut valid = Valid {
        supplier_id: checks.take(
            input
                .supplier_id
                .filter(|id| *id > 0)
                .ok_or_else(|| FieldError::new("supplier_id", BLANK)),
        ),
        external_item_ref: checks.take(required_text(
            "external_item_ref",
            &input.external_item_ref,
            100,
        )),
        currency_code: checks.take(currency_code(&input.currency_code)),
        min_quantity: checks.take(money("min_quantity", &input.min_quantity)),
        max_quantity: None,
        unit_price: checks.take(money("unit_price", &input.unit_price)),
        effective_on: checks
            .take(date("effective_on", &input.effective_on))
            .unwrap_or_default(),
        effective_until: checks.take(date("effective_until", &input.effective_until)),
        active: input.active,
    };
    valid.max_quantity = checks.take(ceiling(&input.max_quantity, valid.min_quantity));
    if valid.effective_on.is_empty() {
        checks.take(Err::<String, _>(FieldError::new("effective_on", BLANK)));
    }
    if valid
        .effective_until
        .as_ref()
        .is_some_and(|until| !valid.effective_on.is_empty() && until < &valid.effective_on)
    {
        checks.take(Err::<String, _>(FieldError::new(
            "effective_until",
            "is before the effective date",
        )));
    }
    checks.finish().map(|()| valid)
}

#[allow(clippy::too_many_arguments)]
async fn overlaps(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    except_id: i64,
    supplier_id: i64,
    item: &str,
    currency: &str,
    min_quantity: Decimal,
    effective_on: &str,
    effective_until: Option<&str>,
) -> Result<bool> {
    let until = effective_until.map(str::to_owned);
    Ok(client
        .query_opt(
            "SELECT 1 FROM supply_chain_purchasing_price_agreements \
             WHERE tenant_id=$9 AND company_id=$1 AND supplier_id=$2 AND lower(external_item_ref)=lower($3) AND currency_code=$4 \
               AND min_quantity=$5 AND id <> $6 AND active \
               AND effective_on <= COALESCE($8::text::date, DATE '9999-12-31') \
               AND $7::text::date <= COALESCE(effective_until, DATE '9999-12-31')",
            &[
                &company_id,
                &supplier_id,
                &item,
                &currency,
                &min_quantity,
                &except_id,
                &effective_on,
                &until,
                &tenant,
            ],
        )
        .await?
        .is_some())
}

fn overlap_refusal() -> Refusal {
    Refusal::Invalid(vec![FieldError::new(
        "effective_on",
        "overlaps another agreement for this supplier, item, currency and minimum quantity",
    )])
}

const LIST_ORDER: &str =
    "supplier_id, external_item_ref, currency_code, min_quantity, effective_on DESC, id";

/// One page of the company's agreements in list order (supplier, item,
/// currency, minimum quantity, newest effective date, id). `after_id` is the
/// last row of the previous page; an id that is not one of this company's
/// agreements (or, when filtered, that supplier's) is not found.
pub(crate) async fn list(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    supplier_id: Option<i64>,
    after_id: Option<i64>,
    limit: i64,
) -> Result<Vec<PriceAgreement>> {
    let limit = limit.clamp(1, MAX_LIMIT);
    let rows = match after_id {
        None => match supplier_id {
            Some(supplier) => {
                let sql = format!(
                    "SELECT {COLUMNS} FROM supply_chain_purchasing_price_agreements \
                     WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3 \
                     ORDER BY {LIST_ORDER} LIMIT $4"
                );
                client
                    .query(&sql, &[&tenant, &company_id, &supplier, &limit])
                    .await?
            }
            None => {
                let sql = format!(
                    "SELECT {COLUMNS} FROM supply_chain_purchasing_price_agreements \
                     WHERE tenant_id=$1 AND company_id=$2 \
                     ORDER BY {LIST_ORDER} LIMIT $3"
                );
                client.query(&sql, &[&tenant, &company_id, &limit]).await?
            }
        },
        Some(id) => {
            let row = get(client, tenant, company_id, id)
                .await?
                .ok_or(bilibi_database::Error::NotFound)?;
            if supplier_id.is_some_and(|s| s != row.supplier_id) {
                return Err(bilibi_database::Error::NotFound);
            }
            let after_key = if supplier_id.is_some() {
                "supplier_id=$3 AND (external_item_ref, currency_code, min_quantity) > ($4, $5, $6)"
            } else {
                "(supplier_id, external_item_ref, currency_code, min_quantity) > ($3, $4, $5, $6)"
            };
            let same_key = "tenant_id=$1 AND company_id=$2 AND supplier_id=$3 \
                            AND external_item_ref=$4 AND currency_code=$5 AND min_quantity=$6";
            let sql = format!(
                "SELECT {COLUMNS} FROM (\
                   (SELECT * FROM supply_chain_purchasing_price_agreements \
                    WHERE {same_key} AND effective_on=$7::text::date AND id > $8 \
                    ORDER BY {LIST_ORDER} LIMIT $9) \
                   UNION ALL \
                   (SELECT * FROM supply_chain_purchasing_price_agreements \
                    WHERE {same_key} AND effective_on < $7::text::date \
                    ORDER BY {LIST_ORDER} LIMIT $9) \
                   UNION ALL \
                   (SELECT * FROM supply_chain_purchasing_price_agreements \
                    WHERE tenant_id=$1 AND company_id=$2 AND {after_key} \
                    ORDER BY {LIST_ORDER} LIMIT $9)\
                 ) AS page \
                 ORDER BY {LIST_ORDER} LIMIT $9"
            );
            client
                .query(
                    &sql,
                    &[
                        &tenant,
                        &company_id,
                        &row.supplier_id,
                        &row.external_item_ref,
                        &row.currency_code,
                        &row.min_quantity,
                        &row.effective_on,
                        &row.id,
                        &limit,
                    ],
                )
                .await?
        }
    };
    rows.iter().map(from_row).collect()
}

/// Agreements in every positive `companies` id. An empty slice reads nothing.
/// Company 0 is never queried.
pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    supplier_id: Option<i64>,
    limit: i64,
) -> Result<Vec<PriceAgreement>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let limit = limit.clamp(1, MAX_LIMIT);
    let sql = format!(
        "SELECT {COLUMNS} FROM supply_chain_purchasing_price_agreements \
         WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0 \
           AND ($3::bigint IS NULL OR supplier_id=$3) \
         ORDER BY supplier_id, external_item_ref, currency_code, min_quantity, effective_on DESC LIMIT $4"
    );
    client
        .query(&sql, &[&tenant, &companies, &supplier_id, &limit])
        .await?
        .iter()
        .map(from_row)
        .collect()
}

const PRICE_COLUMNS: &str = "p.id,p.supplier_id,p.external_item_ref,p.currency_code,p.min_quantity,p.unit_price,p.effective_on::text,p.effective_until::text,p.active,p.inserted_at,p.updated_at,p.company_id,p.max_quantity";

fn price_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "item" => "p.external_item_ref",
        "currency" => "p.currency_code",
        "minimum" => "p.min_quantity",
        "maximum" => "p.max_quantity",
        "price" => "p.unit_price",
        "from" => "p.effective_on",
        "until" => "p.effective_until",
        "state" => "p.active",
        _ => "s.name",
    };
    crate::browse::order_sql(expr, browse.descending, "p.id DESC")
}

pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<PriceAgreement>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let from = r#"FROM supply_chain_purchasing_price_agreements p
        JOIN supply_chain_purchasing_suppliers s
          ON s.id=p.supplier_id AND s.company_id=p.company_id AND s.tenant_id=p.tenant_id
        LEFT JOIN companies c ON c.tenant_id=p.tenant_id AND c.id=p.company_id
        WHERE p.tenant_id=$1 AND p.company_id = ANY($2) AND p.company_id > 0
          AND ($3::text IS NULL OR s.name ILIKE $3 ESCAPE '\'
               OR s.code ILIKE $3 ESCAPE '\'
               OR p.external_item_ref ILIKE $3 ESCAPE '\')"#;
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
                "SELECT {PRICE_COLUMNS} {from} ORDER BY {} LIMIT $4 OFFSET $5",
                price_sort(browse)
            ),
            &[&tenant, &companies, &pattern, &limit, &offset],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::ListPage { rows, total })
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    id: i64,
) -> Result<Option<PriceAgreement>> {
    client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_price_agreements \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3"
            ),
            &[&tenant, &company_id, &id],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

fn order_quantity(quantity: Decimal) -> std::result::Result<(), FieldError> {
    if quantity.round_dp(4) != quantity {
        return Err(FieldError::new(
            "quantity",
            "has more than 4 decimal places",
        ));
    }
    if quantity <= Decimal::ZERO {
        return Err(FieldError::new("quantity", "must be greater than 0"));
    }
    if quantity >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new("quantity", "must be less than 1E+16"));
    }
    Ok(())
}

/// The active agreement with the greatest minimum quantity at or below
/// `quantity` whose ceiling, if any, is above it, then the latest effective date. None when nothing matches.
/// Currency, the item reference, the quantity and `on` are judged as an order
/// line judges them; a value that fails is a field error.
pub(crate) async fn quote(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    ask: PriceAsk<'_>,
    item: &str,
    quantity: Decimal,
) -> Result<std::result::Result<Option<PriceQuote>, FieldError>> {
    let on = match ask.on {
        Some(value) => match date("on", value) {
            Ok(parsed) => parsed,
            Err(error) => return Ok(Err(error)),
        },
        None => None,
    };
    let currency = match currency_code(ask.currency_code) {
        Ok(value) => value,
        Err(error) => return Ok(Err(error)),
    };
    let item = match optional_text("external_item_ref", item, 100) {
        Ok(value) => value,
        Err(error) => return Ok(Err(error)),
    };
    if let Err(error) = order_quantity(quantity) {
        return Ok(Err(error));
    }
    let Some(item) = item else {
        return Ok(Ok(None));
    };
    let Some(row) = client
        .query_opt(
            "SELECT id, unit_price FROM supply_chain_purchasing_price_agreements \
             WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3 AND currency_code=$4 \
               AND lower(external_item_ref)=lower($5) AND active \
               AND effective_on <= COALESCE($6::text::date, (now() AT TIME ZONE 'UTC')::date) \
               AND (effective_until IS NULL OR effective_until >= COALESCE($6::text::date, (now() AT TIME ZONE 'UTC')::date)) \
               AND min_quantity <= $7 AND (max_quantity IS NULL OR $7 < max_quantity) \
             ORDER BY min_quantity DESC, effective_on DESC, id DESC LIMIT 1",
            &[
                &tenant,
                &company_id,
                &ask.supplier_id,
                &currency,
                &item,
                &on,
                &quantity,
            ],
        )
        .await?
    else {
        return Ok(Ok(None));
    };
    Ok(Ok(Some(PriceQuote {
        price_agreement_id: row.try_get(0)?,
        unit_price: row.try_get(1)?,
    })))
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    input: &NewPriceAgreement,
) -> Result<Outcome<PriceAgreement>> {
    let valid = match validate_new(input) {
        Ok(valid) => valid,
        Err(errors) => return Ok(Outcome::Refused(Refusal::Invalid(errors))),
    };
    if overlaps(
        tx.sql(),
        tenant,
        company_id,
        0,
        valid.supplier_id,
        &valid.external_item_ref,
        &valid.currency_code,
        valid.min_quantity,
        &valid.effective_on,
        valid.effective_until.as_deref(),
    )
    .await?
    {
        return Ok(Outcome::Refused(overlap_refusal()));
    }
    if let Err(refusal) =
        crate::orders::active_supplier(tx.sql(), tenant, company_id, valid.supplier_id).await?
    {
        return Ok(Outcome::Refused(refusal));
    }
    let created = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_purchasing_price_agreements(tenant_id,company_id,supplier_id,external_item_ref,currency_code,min_quantity,unit_price,effective_on,effective_until,active,max_quantity,inserted_at,updated_at) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::date,$9::text::date,$10,$11,now(),now()) RETURNING {COLUMNS}"
                        ),
                        &[
                            &tenant, &company_id, &valid.supplier_id, &valid.external_item_ref, &valid.currency_code,
                            &valid.min_quantity, &valid.unit_price, &valid.effective_on, &valid.effective_until, &valid.active, &valid.max_quantity,
                        ],
                    )
                    .await?;
                let created = from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.price_agreement".into(),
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

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    id: i64,
    changes: &PriceAgreementChanges,
) -> Result<Outcome<PriceAgreement>> {
    let Some(current) = get(tx.sql(), tenant, company_id, id).await? else {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "price_agreement_id",
            INVALID,
        )])));
    };
    let mut checks = Checks::default();
    let mut next = current.clone();
    if let Some(value) = &changes.min_quantity {
        next.min_quantity = checks.take(money("min_quantity", value));
    }
    if let Some(value) = &changes.max_quantity {
        next.max_quantity = checks.take(ceiling(value, next.min_quantity));
    } else if let Some(max) = next.max_quantity {
        if max <= next.min_quantity {
            checks.take(Err::<(), _>(FieldError::new(
                "max_quantity",
                "must be greater than the minimum quantity",
            )));
        }
    }
    if let Some(value) = &changes.unit_price {
        next.unit_price = checks.take(money("unit_price", value));
    }
    if let Some(value) = &changes.effective_on {
        next.effective_on = checks.take(date("effective_on", value)).unwrap_or_default();
        if next.effective_on.is_empty() {
            checks.take(Err::<String, _>(FieldError::new("effective_on", BLANK)));
        }
    }
    if let Some(value) = &changes.effective_until {
        next.effective_until = checks.take(date("effective_until", value));
    }
    if let Some(active) = changes.active {
        next.active = active;
    }
    if next
        .effective_until
        .as_ref()
        .is_some_and(|until| until < &next.effective_on)
    {
        checks.take(Err::<String, _>(FieldError::new(
            "effective_until",
            "is before the effective date",
        )));
    }
    if let Err(errors) = checks.finish() {
        return Ok(Outcome::Refused(Refusal::Invalid(errors)));
    }
    if overlaps(
        tx.sql(),
        tenant,
        company_id,
        current.id,
        current.supplier_id,
        &current.external_item_ref,
        &current.currency_code,
        next.min_quantity,
        &next.effective_on,
        next.effective_until.as_deref(),
    )
    .await?
    {
        return Ok(Outcome::Refused(overlap_refusal()));
    }
    let updated = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_purchasing_price_agreements \
                             SET min_quantity=$3,unit_price=$4,effective_on=$5::text::date,effective_until=$6::text::date,active=$7,max_quantity=$8,updated_at=now() \
                             WHERE tenant_id=$9 AND company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                        ),
                        &[
                            &company_id,
                            &current.id,
                            &next.min_quantity,
                            &next.unit_price,
                            &next.effective_on,
                            &next.effective_until,
                            &next.active,
                            &next.max_quantity,
                            &tenant,
                        ],
                    )
                    .await?;
                let updated = from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.price_agreement".into(),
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

macro_rules! save {
    ($self:ident, $db:ident, $scope:expr, $company:expr, $action:literal, |$tx:ident| $body:expr) => {{
        let client = $db.get_mut().await?;
        let Some(mut $tx) = $self
            .begin(client, $scope, $company, CONFIGURE, $action)
            .await?
        else {
            return Ok(Outcome::CompanyArchived);
        };
        let outcome = $body.await?;
        finish($tx, &outcome).await?;
        Ok(outcome)
    }};
}

impl Purchasing {
    /// The company's price agreements, newest effective date first within a break.
    /// Reads the first page; see [`Purchasing::list_price_agreements_after`] to go on.
    pub async fn list_price_agreements(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<PriceAgreement>> {
        self.list_price_agreements_after(db, scope, company_id, supplier_id, None, limit)
            .await
    }

    /// One page of price agreements in a stable order. Pass the `id` of the last
    /// row of the previous page as `after_id` (`None` for the first page); a page
    /// shorter than the effective limit (`100` when `limit` is `0`, else clamped
    /// to `1..=500`) is the last. An `after_id` that is not in the listed company
    /// and supplier is not found.
    pub async fn list_price_agreements_after(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: Option<i64>,
        after_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<PriceAgreement>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        list(
            &**client,
            scope.tenant(),
            company_id,
            supplier_id,
            after_id,
            if limit == 0 { DEFAULT_LIMIT } else { limit },
        )
        .await
    }

    /// Price agreements in each company of `companies`. An empty slice returns
    /// no rows. Company 0 is not found. Every id must be an operating company
    /// where the actor holds [`VIEW`]. A current company is not required.
    pub async fn list_price_agreements_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        supplier_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<PriceAgreement>> {
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let client = db.get().await?;
        crate::prove_companies(&**client, scope, companies, VIEW).await?;
        list_in(
            &**client,
            scope.tenant(),
            companies,
            supplier_id,
            if limit == 0 { DEFAULT_LIMIT } else { limit },
        )
        .await
    }

    pub async fn get_price_agreement(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Option<PriceAgreement>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        get(&**client, scope.tenant(), company_id, id).await
    }

    /// The unit price a purchase order line would take when its price is left blank.
    /// Currency, the item reference, the quantity and the date are judged as an
    /// order line judges them. A value that fails is a field error.
    pub async fn quote_price(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        supplier_id: i64,
        currency_code: &str,
        external_item_ref: &str,
        quantity: Decimal,
        on: Option<&str>,
    ) -> Result<std::result::Result<Option<PriceQuote>, FieldError>> {
        let client = db.get().await?;
        authorize(&**client, scope, company_id, VIEW).await?;
        quote(
            &**client,
            scope.tenant(),
            company_id,
            PriceAsk {
                supplier_id,
                currency_code,
                on,
            },
            external_item_ref,
            quantity,
        )
        .await
    }

    pub async fn create_price_agreement(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewPriceAgreement,
    ) -> Result<Outcome<PriceAgreement>> {
        let tenant = scope.tenant();
        save!(
            self,
            db,
            scope,
            company_id,
            "supply_chain.purchasing.price_agreement.save",
            |tx| { create(&mut tx, tenant, company_id, input) }
        )
    }

    pub async fn update_price_agreement(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        changes: &PriceAgreementChanges,
    ) -> Result<Outcome<PriceAgreement>> {
        let tenant = scope.tenant();
        save!(
            self,
            db,
            scope,
            company_id,
            "supply_chain.purchasing.price_agreement.save",
            |tx| { update(&mut tx, tenant, company_id, id, changes) }
        )
    }
}
