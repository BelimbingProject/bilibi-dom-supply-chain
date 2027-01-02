//! Suppliers: Bilimbi's `Supplier` changeset rules and the table's SQL. The
//! address fields follow Core Address's shape (lines, locality, postcode,
//! country ISO code, first-level division code) so a later move to a shared
//! party record is a copy, not a translation. Private to the facade.
use crate::supplier_events::{self, registration_key};
use crate::validate::{
    code, country_iso, email, optional_text, required_text, Checks, INVALID, TAKEN,
};
use crate::vendor_rights::{self, Adding};
use crate::{FieldError, NewSupplier, Outcome, Refusal, Supplier, SupplierChanges};
use bilibi_database::{Change, MutationTransaction, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio_postgres::{GenericClient, Row};

const COLUMNS: &str = "id,code,name,contact_name,email,phone,address_line1,address_line2,address_line3,locality,postcode,country_iso,admin1_code,active,inserted_at,updated_at,party_kind,party_id,company_id";

fn from_row(row: &Row) -> Result<Supplier> {
    Ok(Supplier {
        id: row.try_get(0)?,
        code: row.try_get(1)?,
        name: row.try_get(2)?,
        contact_name: row.try_get(3)?,
        email: row.try_get(4)?,
        phone: row.try_get(5)?,
        address_line1: row.try_get(6)?,
        address_line2: row.try_get(7)?,
        address_line3: row.try_get(8)?,
        locality: row.try_get(9)?,
        postcode: row.try_get(10)?,
        country_iso: row.try_get(11)?,
        admin1_code: row.try_get(12)?,
        active: row.try_get(13)?,
        inserted_at: row.try_get(14)?,
        updated_at: row.try_get(15)?,
        party_kind: row.try_get(16)?,
        party_id: row.try_get(17)?,
        company_id: row.try_get(18)?,
    })
}

/// The audit view of a supplier: its facts, not its bookkeeping stamps.
fn to_json(supplier: &Supplier) -> Value {
    json!({
        "id": supplier.id, "code": supplier.code, "name": supplier.name,
        "contact_name": supplier.contact_name, "email": supplier.email, "phone": supplier.phone,
        "address_line1": supplier.address_line1, "address_line2": supplier.address_line2,
        "address_line3": supplier.address_line3, "locality": supplier.locality,
        "postcode": supplier.postcode, "country_iso": supplier.country_iso,
        "admin1_code": supplier.admin1_code, "active": supplier.active,
        "party_kind": supplier.party_kind, "party_id": supplier.party_id,
    })
}

fn browse_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "name" => "s.name",
        "contact" => "COALESCE(s.contact_name, '')",
        "location" => "concat_ws(', ', s.locality, s.country_iso)",
        "state" => "CASE WHEN s.active THEN 0 ELSE 1 END",
        _ => "s.code",
    };
    crate::browse::order_sql(expr, browse.descending, "s.code, s.id")
}

/// One page of suppliers matching name or code, plus the count of every
/// match. Inactive suppliers are included.
pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<Supplier>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let from = r#"FROM supply_chain_purchasing_suppliers s
        LEFT JOIN companies c ON c.tenant_id=s.tenant_id AND c.id=s.company_id
        WHERE s.tenant_id=$1 AND s.company_id = ANY($2) AND s.company_id > 0
          AND ($3::text IS NULL OR s.name ILIKE $3 ESCAPE '\'
               OR s.code ILIKE $3 ESCAPE '\')"#;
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
                crate::browse::qualify(COLUMNS, "s"),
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
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    active_only: bool,
) -> Result<Vec<Supplier>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM supply_chain_purchasing_suppliers WHERE tenant_id=$1 AND company_id=$2{} ORDER BY code",
        if active_only { " AND active" } else { "" }
    );
    client
        .query(&sql, &[&tenant, &company_id])
        .await?
        .iter()
        .map(from_row)
        .collect()
}

/// Suppliers in every positive `companies` id. An empty slice reads nothing.
/// Company 0 is never queried.
pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    active_only: bool,
) -> Result<Vec<Supplier>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let sql = format!(
        "SELECT {COLUMNS} FROM supply_chain_purchasing_suppliers \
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

/// Supplier ids in `companies` whose name or code matches `pattern`
/// (`pattern` is already an escaped `ILIKE` pattern).
pub(crate) async fn ids_matching(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    pattern: &str,
) -> Result<Vec<i64>> {
    let rows = client
        .query(
            r#"SELECT id FROM supply_chain_purchasing_suppliers
               WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0
                 AND (name ILIKE $3 ESCAPE '\' OR code ILIKE $3 ESCAPE '\')"#,
            &[&tenant, &companies, &pattern],
        )
        .await?;
    rows.iter().map(|row| Ok(row.try_get(0)?)).collect()
}

/// Names of supplier ids in `companies`.
pub(crate) async fn names_for(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    companies: &[i64],
    ids: &[i64],
) -> Result<HashMap<i64, String>> {
    let rows = client
        .query(
            "SELECT id, name FROM supply_chain_purchasing_suppliers WHERE tenant_id=$1 AND company_id = ANY($2) AND id = ANY($3)",
            &[&tenant, &companies, &ids],
        )
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect()
}

/// The company's suppliers among `ids`, in any order.
pub(crate) async fn by_ids(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    ids: &[i64],
) -> Result<Vec<Supplier>> {
    client
        .query(
            &format!("SELECT {COLUMNS} FROM supply_chain_purchasing_suppliers WHERE tenant_id=$1 AND company_id=$2 AND id = ANY($3)"),
            &[&tenant, &company_id, &ids],
        )
        .await?
        .iter()
        .map(from_row)
        .collect()
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    supplier_id: i64,
) -> Result<Option<Supplier>> {
    client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM supply_chain_purchasing_suppliers WHERE tenant_id=$1 AND company_id=$2 AND id=$3"),
            &[&tenant, &company_id, &supplier_id],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// A supplier as `create_changeset/2` accepts it.
#[derive(Default)]
pub(crate) struct Valid {
    code: String,
    name: String,
    contact_name: Option<String>,
    email: Option<String>,
    phone: Option<String>,
    address_line1: Option<String>,
    address_line2: Option<String>,
    address_line3: Option<String>,
    locality: Option<String>,
    postcode: Option<String>,
    country_iso: Option<String>,
    admin1_code: Option<String>,
}

fn validate(input: &NewSupplier) -> std::result::Result<Valid, Vec<FieldError>> {
    let mut checks = Checks::default();
    let valid = Valid {
        code: checks.take(code("code", &input.code, 50)),
        name: checks.take(required_text("name", &input.name, 200)),
        contact_name: checks.take(optional_text("contact_name", &input.contact_name, 200)),
        email: checks.take(email("email", &input.email, 255)),
        phone: checks.take(optional_text("phone", &input.phone, 50)),
        address_line1: checks.take(optional_text("address_line1", &input.address_line1, 255)),
        address_line2: checks.take(optional_text("address_line2", &input.address_line2, 255)),
        address_line3: checks.take(optional_text("address_line3", &input.address_line3, 255)),
        locality: checks.take(optional_text("locality", &input.locality, 120)),
        postcode: checks.take(optional_text("postcode", &input.postcode, 20)),
        country_iso: checks.take(country_iso("country_iso", &input.country_iso)),
        admin1_code: checks.take(optional_text("admin1_code", &input.admin1_code, 20)),
    };
    checks.finish().map(|()| valid)
}

/// The caller holds the company's writable lock, so this read decides the
/// unique `(company_id, code)` constraint before the insert can hit it.
async fn code_taken(
    client: &(impl GenericClient + Sync),
    company_id: i64,
    code: &str,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM supply_chain_purchasing_suppliers WHERE company_id=$1 AND code=$2",
            &[&company_id, &code],
        )
        .await?
        .is_some())
}

pub(crate) async fn prepare_create(
    client: &(impl GenericClient + Sync),
    company_id: i64,
    input: &NewSupplier,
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
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    events: &bilibi_events::Events,
    tenant: i64,
    company_id: i64,
    input: &NewSupplier,
) -> Result<Outcome<Supplier>> {
    if let Err(refusal) = vendor_rights::check(tx.sql(), scope, Adding::Supplier).await? {
        return Ok(Outcome::Refused(refusal));
    }
    let valid = match prepare_create(tx.sql(), company_id, input).await? {
        Ok(valid) => valid,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let active = input.active;
    let organisation = match link_company(tx, scope, parties, company_id, &valid).await? {
        Ok(id) => id,
        Err(errors) => return Ok(Outcome::Refused(Refusal::Invalid(errors))),
    };
    let created = insert(
        tx,
        events,
        tenant,
        company_id,
        "company".to_owned(),
        organisation,
        active,
        valid,
    )
    .await?;
    Ok(Outcome::Saved(created))
}

/// Adds a supplier for a Core company that already exists, never creating one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_for_party(
    tx: &mut MutationTransaction<'_>,
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    events: &bilibi_events::Events,
    tenant: i64,
    company_id: i64,
    party_id: i64,
    input: &NewSupplier,
) -> Result<Outcome<Supplier>> {
    if let Err(refusal) = vendor_rights::check(tx.sql(), scope, Adding::Link).await? {
        return Ok(Outcome::Refused(refusal));
    }
    let valid = match prepare_create(tx.sql(), company_id, input).await? {
        Ok(valid) => valid,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let active = input.active;
    match link_existing_party(tx, scope, parties, company_id, party_id).await? {
        Ok(()) => {}
        Err(errors) => return Ok(Outcome::Refused(Refusal::Invalid(errors))),
    }
    let created = insert(
        tx,
        events,
        tenant,
        company_id,
        "company".to_owned(),
        party_id,
        active,
        valid,
    )
    .await?;
    Ok(Outcome::Saved(created))
}

/// Stores one supplier row for an already-proven Core party and records its
/// registration event in the same mutation.
#[allow(clippy::too_many_arguments)]
async fn insert(
    tx: &mut MutationTransaction<'_>,
    events: &bilibi_events::Events,
    tenant: i64,
    company_id: i64,
    party_kind: String,
    party_id: i64,
    active: bool,
    valid: Valid,
) -> Result<Supplier> {
    let created = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_purchasing_suppliers(tenant_id,company_id,code,name,contact_name,email,phone,address_line1,address_line2,address_line3,locality,postcode,country_iso,admin1_code,active,party_kind,party_id,inserted_at,updated_at) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING {COLUMNS}"
                        ),
                        &[
                            &tenant, &company_id, &valid.code, &valid.name, &valid.contact_name,
                            &valid.email, &valid.phone, &valid.address_line1, &valid.address_line2,
                            &valid.address_line3, &valid.locality, &valid.postcode, &valid.country_iso,
                            &valid.admin1_code, &active, &party_kind, &party_id,
                        ],
                    )
                    .await?;
                let created = from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.supplier".into(),
                    id: created.id,
                    old: json!({}),
                    new: to_json(&created),
                };
                Ok((created, vec![change]))
            })
        })
        .await?;
    supplier_events::register(events, tx, &created, registration_key(&created)).await?;
    supplier_events::status_changed(events, tx, true, &created).await?;
    Ok(created)
}

/// The buying company's supplier already bound to this Core company, if any.
pub(crate) async fn get_by_party(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    party_id: i64,
) -> Result<Option<Supplier>> {
    if party_id < 1 {
        return Ok(None);
    }
    client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_suppliers \
                 WHERE tenant_id=$1 AND company_id=$2 AND party_kind='company' AND party_id=$3"
            ),
            &[&tenant, &company_id, &party_id],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// The buying company's vendor relationship points at a new organisation that
/// carries this supplier's name and code. Finance reads that same relationship.
async fn link_company(
    tx: &mut MutationTransaction<'_>,
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    company_id: i64,
    valid: &Valid,
) -> Result<std::result::Result<i64, Vec<FieldError>>> {
    link_party_company(
        tx,
        scope,
        parties,
        company_id,
        &valid.code,
        &valid.name,
        valid.email.as_deref(),
        valid.phone.as_deref(),
    )
    .await
}

/// Points the buying company's vendor relationship at a Core company that
/// already exists. Unlike [`link_party_company`] it never creates one.
async fn link_existing_party(
    tx: &mut MutationTransaction<'_>,
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    company_id: i64,
    party_id: i64,
) -> Result<std::result::Result<(), Vec<FieldError>>> {
    // Core proves the company is live, unarchived and reachable by this actor;
    // a number alone is never taken as one, and an existing relationship does
    // not stand in for that proof.
    let Ok(target_id) = bilibi_party_ids::OrganisationId::new(party_id) else {
        return Ok(Err(vec![FieldError::new("party_id", "does not exist")]));
    };
    match parties.organisation(tx.sql(), scope, target_id).await {
        Ok(_) => {}
        Err(bilibi_database::Error::NotFound) => {
            return Ok(Err(vec![FieldError::new("party_id", "does not exist")]));
        }
        Err(bilibi_database::Error::Forbidden) => {
            return Ok(Err(vec![FieldError::new(
                "party_id",
                "is archived or not available",
            )]));
        }
        Err(error) => return Err(error),
    }
    ensure_vendor_relationship(tx, scope, parties, company_id, target_id).await
}

/// Ensures the buying company has a current `vendor` relationship to `target_id`.
async fn ensure_vendor_relationship(
    tx: &mut MutationTransaction<'_>,
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    company_id: i64,
    target_id: bilibi_party_ids::OrganisationId,
) -> Result<std::result::Result<(), Vec<FieldError>>> {
    let source = bilibi_party_ids::OrganisationId::new(company_id)
        .map_err(|_| bilibi_database::Error::Invalid)?;
    let Some(role) = bilibi_company::relationship_role_by_code(tx.sql(), scope, "vendor")
        .await?
        .filter(|role| !role.retired())
    else {
        // TODO(copy): a missing vendor role has no sentence of its own.
        return Ok(Err(vec![FieldError::new("record", INVALID)]));
    };
    let target = bilibi_party::PartyId::Organisation(target_id);
    if bilibi_company::current_relationship(tx.sql(), scope, source, target, role.id)
        .await?
        .is_some()
    {
        return Ok(Ok(()));
    }
    let input = bilibi_party::RelationshipInput {
        source_organisation_id: source,
        target,
        role_id: role.id,
        dates: bilibi_party::EffectiveDates::new(None, None)
            .map_err(|_| bilibi_database::Error::Invalid)?,
    };
    match bilibi_company::assign_relationship(tx, scope, parties, &input).await {
        Ok(bilibi_company::TypeOutcome::Saved(_)) => Ok(Ok(())),
        Ok(bilibi_company::TypeOutcome::Refused(errors)) => Ok(Err(company_errors(errors))),
        Err(bilibi_company::WriteError::Invalid(errors)) => Ok(Err(company_errors(errors))),
        Err(bilibi_company::WriteError::Access(error)) => Err(error),
        Err(_) => Err(bilibi_database::Error::Internal),
    }
}

/// Creates the Core organisation for a trading party and points the buying
/// company's vendor relationship at it. Shared by suppliers and forwarders.
pub(crate) async fn link_party_company(
    tx: &mut MutationTransaction<'_>,
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    company_id: i64,
    code: &str,
    name: &str,
    email: Option<&str>,
    phone: Option<&str>,
) -> Result<std::result::Result<i64, Vec<FieldError>>> {
    let created = match bilibi_company::create(
        tx,
        scope,
        &bilibi_company::NewCompany {
            name: name.to_owned(),
            code: Some(code.to_owned()),
            email: email.map(str::to_owned),
            phone: phone.map(str::to_owned),
            status: Some("active".into()),
            ..bilibi_company::NewCompany::default()
        },
    )
    .await?
    {
        bilibi_company::CreateOutcome::Created(company) => company,
        bilibi_company::CreateOutcome::Refused(errors) => return Ok(Err(company_errors(errors))),
    };
    let organisation = created.organisation_id()?;
    if let Err(errors) =
        ensure_vendor_relationship(tx, scope, parties, company_id, organisation).await?
    {
        return Ok(Err(errors));
    }
    Ok(Ok(created.id))
}

fn company_errors(
    errors: Vec<bilibi_agent_api::FieldError<std::borrow::Cow<'static, str>>>,
) -> Vec<FieldError> {
    errors
        .into_iter()
        .map(|error| {
            let field = match error.field.as_ref() {
                "name" => "name",
                "code" => "code",
                "email" => "email",
                "phone" => "phone",
                _ => "record",
            };
            FieldError::new(field, error.message)
        })
        .collect()
}

/// A vendor relationship and the purchasing supplier that holds it, if any.
#[derive(Clone, Debug)]
pub(crate) struct SharedParty {
    pub kind: String,
    pub id: i64,
    pub code: String,
    pub name: String,
    /// The holding supplier's ID and code.
    pub holder: Option<(i64, String)>,
}

pub(crate) async fn vendor_parties(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
) -> Result<Vec<SharedParty>> {
    let rows = client
        .query(
            "SELECT 'company', c.id, c.code, c.name, s.id, s.code \
             FROM company_relationships r \
             JOIN company_relationship_roles role \
               ON role.tenant_id = r.tenant_id AND role.id = r.role_id AND role.code = 'vendor' \
             JOIN companies c \
               ON c.tenant_id = r.tenant_id AND c.id = r.target_organisation_id AND c.deleted_at IS NULL \
             LEFT JOIN supply_chain_purchasing_suppliers s \
               ON s.tenant_id = r.tenant_id AND s.company_id = r.source_organisation_id \
              AND s.party_kind = 'company' AND s.party_id = c.id \
             WHERE r.tenant_id = $1 AND r.source_organisation_id = $2 AND r.unlinked_at IS NULL \
               AND r.target_organisation_id IS NOT NULL \
               AND (r.effective_from IS NULL OR r.effective_from <= (SELECT base_company_today($1,$2))) \
               AND (r.effective_to IS NULL OR r.effective_to >= (SELECT base_company_today($1,$2))) \
             UNION ALL \
             SELECT 'person', p.id, '', p.name, s.id, s.code \
             FROM company_relationships r \
             JOIN company_relationship_roles role \
               ON role.tenant_id = r.tenant_id AND role.id = r.role_id AND role.code = 'vendor' \
             JOIN persons p \
               ON p.tenant_id = r.tenant_id AND p.id = r.target_person_id AND p.retired_at IS NULL \
             LEFT JOIN supply_chain_purchasing_suppliers s \
               ON s.tenant_id = r.tenant_id AND s.company_id = r.source_organisation_id \
              AND s.party_kind = 'person' AND s.party_id = p.id \
             WHERE r.tenant_id = $1 AND r.source_organisation_id = $2 AND r.unlinked_at IS NULL \
               AND r.target_person_id IS NOT NULL \
               AND (r.effective_from IS NULL OR r.effective_from <= (SELECT base_company_today($1,$2))) \
               AND (r.effective_to IS NULL OR r.effective_to >= (SELECT base_company_today($1,$2))) \
             ORDER BY 3, 4",
            &[&tenant, &company_id],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(SharedParty {
                kind: row.try_get(0)?,
                id: row.try_get(1)?,
                code: row.try_get(2)?,
                name: row.try_get(3)?,
                holder: row
                    .try_get::<_, Option<i64>>(4)?
                    .zip(row.try_get::<_, Option<String>>(5)?),
            })
        })
        .collect()
}

/// `update_changeset/2`: the given fields over the stored ones, checked by
/// the same rules as a new supplier's details.
fn apply(
    current: &Supplier,
    changes: &SupplierChanges,
) -> std::result::Result<Supplier, Vec<FieldError>> {
    let mut checks = Checks::default();
    let mut next = current.clone();
    let optional =
        |checks: &mut Checks, field, value: &Option<String>, max, into: &mut Option<String>| {
            if let Some(value) = value {
                *into = checks.take(optional_text(field, value, max));
            }
        };
    if let Some(name) = &changes.name {
        next.name = checks.take(required_text("name", name, 200));
    }
    optional(
        &mut checks,
        "contact_name",
        &changes.contact_name,
        200,
        &mut next.contact_name,
    );
    if let Some(value) = &changes.email {
        next.email = checks.take(email("email", value, 255));
    }
    optional(&mut checks, "phone", &changes.phone, 50, &mut next.phone);
    optional(
        &mut checks,
        "address_line1",
        &changes.address_line1,
        255,
        &mut next.address_line1,
    );
    optional(
        &mut checks,
        "address_line2",
        &changes.address_line2,
        255,
        &mut next.address_line2,
    );
    optional(
        &mut checks,
        "address_line3",
        &changes.address_line3,
        255,
        &mut next.address_line3,
    );
    optional(
        &mut checks,
        "locality",
        &changes.locality,
        120,
        &mut next.locality,
    );
    optional(
        &mut checks,
        "postcode",
        &changes.postcode,
        20,
        &mut next.postcode,
    );
    if let Some(value) = &changes.country_iso {
        next.country_iso = checks.take(country_iso("country_iso", value));
    }
    optional(
        &mut checks,
        "admin1_code",
        &changes.admin1_code,
        20,
        &mut next.admin1_code,
    );
    if let Some(active) = changes.active {
        next.active = active;
    }
    checks.finish().map(|()| next)
}

pub(crate) struct Update {
    current: Supplier,
    next: Supplier,
    pub(crate) link: Option<SharedParty>,
}

impl Update {
    pub(crate) fn previous_email(&self) -> Option<&str> {
        self.current.email.as_deref()
    }
}

pub(crate) async fn prepare_update(
    client: &(impl GenericClient + Sync),
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    company_id: i64,
    supplier_id: i64,
    changes: &SupplierChanges,
) -> Result<std::result::Result<Update, Refusal>> {
    let Some(current) = get(client, scope.tenant(), company_id, supplier_id).await? else {
        return Ok(Err(Refusal::SupplierNotFound));
    };
    // A page drawn before someone else's change: write nothing and say so.
    if changes
        .expected_active
        .is_some_and(|shown| shown != current.active)
    {
        let already = Refusal::already("Supplier", &current.code, current.active);
        return Ok(Err(already));
    }
    let mut next = match apply(&current, changes) {
        Ok(next) => next,
        Err(errors) => return Ok(Err(Refusal::Invalid(errors))),
    };
    if (next.email != current.email || next.active != current.active)
        && crate::order_email::leaving(client, scope.tenant(), company_id, None, Some(supplier_id))
            .await?
    {
        return Ok(Err(Refusal::EmailPending));
    }
    let link = match &changes.party {
        None => None,
        Some((kind, id)) => match linkable(client, scope, parties, &current, kind, *id).await? {
            Ok(party) => {
                next.party_kind = Some(party.kind.clone());
                next.party_id = Some(party.id);
                Some(party)
            }
            Err(message) => {
                return Ok(Err(Refusal::Invalid(vec![FieldError::new(
                    "party_id", message,
                )])))
            }
        },
    };
    Ok(Ok(Update {
        current,
        next,
        link,
    }))
}

/// The vendor an unlinked supplier may be linked to: one of its company's
/// vendors that no supplier with records holds, and for a company, one Core
/// still proves.
async fn linkable(
    client: &(impl GenericClient + Sync),
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    supplier: &Supplier,
    kind: &str,
    id: i64,
) -> Result<std::result::Result<SharedParty, String>> {
    if supplier.party_id.is_some() {
        return Ok(Err("cannot change once the supplier is linked".into()));
    }
    let Some(party) = vendor_parties(client, scope.tenant(), supplier.company_id)
        .await?
        .into_iter()
        .find(|party| party.kind == kind && party.id == id)
    else {
        return Ok(Err(
            "must be linked to this company as a vendor first".into()
        ));
    };
    if let Some((holder, code)) = &party.holder {
        let tenant = scope.tenant();
        if crate::supplier_records::any(client, tenant, supplier.company_id, *holder).await? {
            return Ok(Err(format!(
                "cannot be moved because supplier {code} has orders or other records"
            )));
        }
    }
    if party.kind == "company" {
        let organisation = bilibi_party_ids::OrganisationId::new(party.id)
            .map_err(|_| bilibi_database::Error::Invalid)?;
        match parties.organisation(client, scope, organisation).await {
            Ok(_) => {}
            Err(bilibi_database::Error::NotFound | bilibi_database::Error::Forbidden) => {
                return Ok(Err("is archived or not available".into()))
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Ok(party))
}

/// The supplier's orders still in progress, whose published facts a new party
/// link must reach.
pub(crate) async fn open_order_ids(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    supplier_id: i64,
) -> Result<Vec<i64>> {
    client
        .query(
            "SELECT id FROM supply_chain_purchasing_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3 AND NOT opening \
               AND status IN ('submitted','approved','sent','partially_received') \
             ORDER BY id",
            &[&tenant, &company_id, &supplier_id],
        )
        .await?
        .iter()
        .map(|row| Ok(row.try_get(0)?))
        .collect()
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &bilibi_tenancy::Scope,
    parties: &bilibi_tenancy::PartyProofs,
    events: &bilibi_events::Events,
    company_id: i64,
    supplier_id: i64,
    changes: &SupplierChanges,
) -> Result<Outcome<Supplier>> {
    let Update {
        current,
        next,
        link,
    } = match prepare_update(tx.sql(), scope, parties, company_id, supplier_id, changes).await? {
        Ok(update) => update,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let duplicate = match link.as_ref().and_then(|party| party.holder.as_ref()) {
        Some((holder, _)) => Some(
            get(tx.sql(), scope.tenant(), company_id, *holder)
                .await?
                .ok_or(bilibi_database::Error::Internal)?,
        ),
        None => None,
    };
    let was_active = current.active;
    let (updated, released) = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::with_capacity(2);
                let mut released = None;
                if let Some(duplicate) = duplicate {
                    let row = sql
                        .query_one(
                            &format!(
                                "UPDATE supply_chain_purchasing_suppliers SET party_kind=NULL,party_id=NULL,active=false,updated_at=now() AT TIME ZONE 'UTC' \
                                 WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                            ),
                            &[&company_id, &duplicate.id],
                        )
                        .await?;
                    let after = from_row(&row)?;
                    changes.push(Change {
                        kind: "supply_chain.purchasing.supplier".into(),
                        id: duplicate.id,
                        old: to_json(&duplicate),
                        new: to_json(&after),
                    });
                    released = Some((duplicate.active, after));
                }
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_purchasing_suppliers SET name=$3,contact_name=$4,email=$5,phone=$6,address_line1=$7,address_line2=$8,address_line3=$9,locality=$10,postcode=$11,country_iso=$12,admin1_code=$13,active=$14,party_kind=$15,party_id=$16,updated_at=now() AT TIME ZONE 'UTC' \
                             WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                        ),
                        &[
                            &company_id, &current.id, &next.name, &next.contact_name, &next.email,
                            &next.phone, &next.address_line1, &next.address_line2, &next.address_line3,
                            &next.locality, &next.postcode, &next.country_iso, &next.admin1_code,
                            &next.active, &next.party_kind, &next.party_id,
                        ],
                    )
                    .await?;
                let updated = from_row(&row)?;
                changes.push(Change {
                    kind: "supply_chain.purchasing.supplier".into(),
                    id: updated.id,
                    old: to_json(&current),
                    new: to_json(&updated),
                });
                Ok(((updated, released), changes))
            })
        })
        .await?;
    if let Some((was_active, released)) = &released {
        supplier_events::status_changed(events, tx, *was_active, released).await?;
    }
    if link.is_some() {
        // A supplier that gave up a vendor keeps its earlier registration
        // event, so each link needs a key of its own.
        let seq = supplier_events::next_key(tx).await?;
        let key = format!("{}:{seq}", registration_key(&updated));
        supplier_events::register(events, tx, &updated, key).await?;
        let links: Vec<Value> = open_order_ids(tx.sql(), scope.tenant(), company_id, supplier_id)
            .await?
            .into_iter()
            .map(|order_id| {
                json!({
                    "company_id": company_id, "order_id": order_id,
                    "supplier_id": updated.id, "party_kind": updated.party_kind,
                    "party_id": updated.party_id, "code": updated.code, "name": updated.name,
                })
            })
            .collect();
        crate::order_events::publish_supplier_links(events, tx, &links).await?;
    }
    let was_active = was_active || (link.is_some() && !updated.active);
    supplier_events::status_changed(events, tx, was_active, &updated).await?;
    Ok(Outcome::Saved(updated))
}

/// The locality and country, as Bilimbi joins the present ones.
pub(crate) fn location(supplier: &Supplier) -> String {
    [
        supplier.locality.as_deref(),
        supplier.country_iso.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}
