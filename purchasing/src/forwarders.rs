//! Forwarders: the parties the company ships through, kept like suppliers
//! (a Core organisation, a fixed code, deactivation only). Private to the
//! facade.
use crate::delivery_types::{Forwarder, ForwarderChanges, NewForwarder};
use crate::validate::{code, email as check_email, optional_text, required_text, Checks, TAKEN};
use crate::{FieldError, Outcome, Refusal};
use bilibi_database::{Change, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use tokio_postgres::{GenericClient, Row};

pub(crate) const FORWARDER_COLUMNS: &str =
    "id,code,name,contact_name,email,phone,active,party_kind,party_id,inserted_at,updated_at";

fn forwarder_from_row(row: &Row) -> Result<Forwarder> {
    Ok(Forwarder {
        id: row.try_get(0)?,
        code: row.try_get(1)?,
        name: row.try_get(2)?,
        contact_name: row.try_get(3)?,
        email: row.try_get(4)?,
        phone: row.try_get(5)?,
        active: row.try_get(6)?,
        party_kind: row.try_get(7)?,
        party_id: row.try_get(8)?,
        inserted_at: row.try_get(9)?,
        updated_at: row.try_get(10)?,
    })
}

pub(crate) fn forwarder_json(forwarder: &Forwarder) -> Value {
    json!({
        "id": forwarder.id, "code": forwarder.code, "name": forwarder.name,
        "contact_name": forwarder.contact_name, "email": forwarder.email,
        "phone": forwarder.phone, "active": forwarder.active,
        "party_kind": forwarder.party_kind, "party_id": forwarder.party_id,
    })
}

pub(crate) async fn list(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    active_only: bool,
) -> Result<Vec<Forwarder>> {
    client
        .query(
            &format!(
                "SELECT {FORWARDER_COLUMNS} FROM supply_chain_purchasing_forwarders \
                 WHERE tenant_id=$1 AND company_id=$2{} ORDER BY code",
                if active_only { " AND active" } else { "" }
            ),
            &[&tenant, &company_id],
        )
        .await?
        .iter()
        .map(forwarder_from_row)
        .collect()
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    forwarder_id: i64,
) -> Result<Option<Forwarder>> {
    client
        .query_opt(
            &format!(
                "SELECT {FORWARDER_COLUMNS} FROM supply_chain_purchasing_forwarders \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3"
            ),
            &[&tenant, &company_id, &forwarder_id],
        )
        .await?
        .as_ref()
        .map(forwarder_from_row)
        .transpose()
}

struct ValidForwarder {
    code: String,
    name: String,
    contact_name: Option<String>,
    email: Option<String>,
    phone: Option<String>,
}

fn validate_forwarder(
    input: &NewForwarder,
) -> std::result::Result<ValidForwarder, Vec<FieldError>> {
    let mut checks = Checks::default();
    let valid = ValidForwarder {
        code: checks.take(code("code", &input.code, 50)),
        name: checks.take(required_text("name", &input.name, 200)),
        contact_name: checks.take(optional_text("contact_name", &input.contact_name, 200)),
        email: checks.take(check_email("email", &input.email, 255)),
        phone: checks.take(optional_text("phone", &input.phone, 50)),
    };
    checks.finish().map(|()| valid)
}

async fn forwarder_code_taken(
    client: &(impl GenericClient + Sync),
    company_id: i64,
    code: &str,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM supply_chain_purchasing_forwarders WHERE company_id=$1 AND code=$2",
            &[&company_id, &code],
        )
        .await?
        .is_some())
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    parties: &bilibi_tenancy::PartyProofs,
    tenant: i64,
    company_id: i64,
    input: &NewForwarder,
) -> Result<Outcome<Forwarder>> {
    if let Err(refusal) =
        crate::vendor_rights::check(tx.sql(), scope, crate::vendor_rights::Adding::Forwarder)
            .await?
    {
        return Ok(Outcome::Refused(refusal));
    }
    let valid = match validate_forwarder(input) {
        Ok(valid) => valid,
        Err(errors) => return Ok(Outcome::Refused(Refusal::Invalid(errors))),
    };
    if forwarder_code_taken(tx.sql(), company_id, &valid.code).await? {
        return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
            "code", TAKEN,
        )])));
    }
    let active = input.active;
    let organisation = match crate::suppliers::link_party_company(
        tx,
        scope,
        parties,
        company_id,
        &valid.code,
        &valid.name,
        valid.email.as_deref(),
        valid.phone.as_deref(),
    )
    .await?
    {
        Ok(id) => id,
        Err(errors) => return Ok(Outcome::Refused(Refusal::Invalid(errors))),
    };
    let party_kind = "company".to_owned();
    let created = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_purchasing_forwarders(tenant_id,company_id,code,name,contact_name,email,phone,active,party_kind,party_id,inserted_at,updated_at) \
                             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING {FORWARDER_COLUMNS}"
                        ),
                        &[
                            &tenant, &company_id, &valid.code, &valid.name, &valid.contact_name,
                            &valid.email, &valid.phone, &active, &party_kind, &organisation,
                        ],
                    )
                    .await?;
                let created = forwarder_from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.forwarder".into(),
                    id: created.id,
                    old: json!({}),
                    new: forwarder_json(&created),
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
    forwarder_id: i64,
    changes: &ForwarderChanges,
) -> Result<Outcome<Forwarder>> {
    let Some(before) = get(tx.sql(), tenant, company_id, forwarder_id).await? else {
        return Ok(Outcome::Refused(Refusal::ForwarderNotFound));
    };
    // A page drawn before someone else's change: write nothing and say so.
    if changes
        .expected_active
        .is_some_and(|shown| shown != before.active)
    {
        let already = Refusal::already("Forwarder", &before.code, before.active);
        return Ok(Outcome::Refused(already));
    }
    let mut checks = Checks::default();
    let name = changes
        .name
        .as_deref()
        .map(|name| checks.take(required_text("name", name, 200)));
    let contact_name = changes
        .contact_name
        .as_deref()
        .map(|value| checks.take(optional_text("contact_name", value, 200)));
    let email = changes
        .email
        .as_deref()
        .map(|value| checks.take(check_email("email", value, 255)));
    let phone = changes
        .phone
        .as_deref()
        .map(|value| checks.take(optional_text("phone", value, 50)));
    if let Err(errors) = checks.finish() {
        return Ok(Outcome::Refused(Refusal::Invalid(errors)));
    }
    let active = changes.active;
    let saved = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_purchasing_forwarders SET \
                             name=COALESCE($4,name), contact_name=CASE WHEN $5 THEN $6 ELSE contact_name END, \
                             email=CASE WHEN $7 THEN $8 ELSE email END, phone=CASE WHEN $9 THEN $10 ELSE phone END, \
                             active=COALESCE($11,active), updated_at=now() AT TIME ZONE 'UTC' \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {FORWARDER_COLUMNS}"
                        ),
                        &[
                            &tenant, &company_id, &forwarder_id, &name,
                            &contact_name.is_some(), &contact_name,
                            &email.is_some(), &email,
                            &phone.is_some(), &phone,
                            &active,
                        ],
                    )
                    .await?;
                let saved = forwarder_from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.forwarder".into(),
                    id: saved.id,
                    old: forwarder_json(&before),
                    new: forwarder_json(&saved),
                };
                Ok((saved, vec![change]))
            })
        })
        .await?;
    Ok(Outcome::Saved(saved))
}
