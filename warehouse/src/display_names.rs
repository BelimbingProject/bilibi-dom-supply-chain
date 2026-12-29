//! Display-name resolution for customers (`base/tenancy` `PartyProofs`) and
//! warehouse locations (optional `factory.inventory.location.list` read contract).
//!
//! Unresolved or unmounted lookups fall back cleanly to the stored code so
//! Supply Chain stays composable without Factory or extra Core permissions.
use bilibi_agent_api::Registry;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_tenancy::{PartyProofs, Scope, PARTY_CODE_LOOKUP_LIMIT};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use tokio_postgres::Client;

const FACTORY_LOCATION_LIST: &str = "factory.inventory.location.list";
const FACTORY_LOCATION_LIMIT: i64 = 500;

fn normalize_kind(kind: Option<&str>) -> Option<&'static str> {
    let raw = kind?.trim();
    if raw.eq_ignore_ascii_case("company")
        || raw.eq_ignore_ascii_case("organisation")
        || raw.eq_ignore_ascii_case("organization")
    {
        Some("company")
    } else if raw.eq_ignore_ascii_case("person") {
        Some("person")
    } else {
        None
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CustomerNames {
    by_party: HashMap<(&'static str, i64), String>,
    by_kind_code: HashMap<(&'static str, String), String>,
    by_code: HashMap<String, String>,
}

impl CustomerNames {
    pub(crate) fn display<'a>(
        &'a self,
        kind: Option<&str>,
        id: Option<i64>,
        code: Option<&'a str>,
    ) -> Option<&'a str> {
        let norm_kind = normalize_kind(kind);
        if let (Some(k), Some(pid)) = (norm_kind, id.filter(|id| *id > 0)) {
            if let Some(name) = self.by_party.get(&(k, pid)) {
                return Some(name.as_str());
            }
        }
        let trimmed = code.map(str::trim).filter(|c| !c.is_empty());
        if let Some(c) = trimmed {
            if let Some(k) = norm_kind {
                if let Some(name) = self.by_kind_code.get(&(k, c.to_owned())) {
                    return Some(name.as_str());
                }
            }
            if let Some(name) = self.by_code.get(c) {
                return Some(name.as_str());
            }
            return Some(c);
        }
        None
    }
}

pub(crate) async fn resolve_customers(
    parties: &PartyProofs,
    db: &Db,
    scope: &Scope,
    refs: &[(Option<&str>, Option<i64>, Option<&str>)],
) -> Result<CustomerNames> {
    if refs.is_empty() {
        return Ok(CustomerNames::default());
    }
    let client = db.get().await?;
    resolve_customers_on(parties, client, scope, refs).await
}

pub(crate) async fn resolve_customers_on(
    parties: &PartyProofs,
    client: &Client,
    scope: &Scope,
    refs: &[(Option<&str>, Option<i64>, Option<&str>)],
) -> Result<CustomerNames> {
    if refs.is_empty() {
        return Ok(CustomerNames::default());
    }
    let mut party_keys: BTreeSet<(&'static str, i64)> = BTreeSet::new();
    for &(kind, id, _) in refs {
        if let (Some(k), Some(pid)) = (normalize_kind(kind), id.filter(|id| *id > 0)) {
            party_keys.insert((k, pid));
        }
    }

    let mut names = CustomerNames::default();
    let keys: Vec<_> = party_keys
        .into_iter()
        .filter_map(|(kind, id)| match kind {
            "company" => OrganisationId::new(id).ok().map(PartyId::Organisation),
            "person" => PersonId::new(id).ok().map(PartyId::Person),
            _ => None,
        })
        .collect();
    match parties.party_identities(client, scope, &keys).await {
        Ok(found) => {
            for ident in found {
                let name = ident.name.trim();
                if !name.is_empty() {
                    names
                        .by_party
                        .insert((ident.record_kind(), ident.record_id()), name.to_owned());
                }
            }
        }
        Err(Error::NotFound | Error::Forbidden) => {}
        Err(err) => return Err(err),
    }

    let mut codes: BTreeSet<String> = BTreeSet::new();
    for &(kind, id, code) in refs {
        let already = normalize_kind(kind)
            .zip(id.filter(|id| *id > 0))
            .is_some_and(|key| names.by_party.contains_key(&key));
        if already {
            continue;
        }
        if let Some(c) = code
            .map(str::trim)
            .filter(|c| !c.is_empty() && c.chars().count() <= 255 && !c.contains('\0'))
        {
            codes.insert(c.to_owned());
        }
    }
    let list: Vec<String> = codes.into_iter().collect();
    for chunk in list.chunks(PARTY_CODE_LOOKUP_LIMIT) {
        match parties.parties_by_codes(client, scope, chunk).await {
            Ok(found) => {
                for ident in found {
                    let display = ident.name.trim();
                    if display.is_empty() {
                        continue;
                    }
                    let kind = match ident.record_kind() {
                        "company" => "company",
                        "person" => "person",
                        _ => continue,
                    };
                    names
                        .by_kind_code
                        .entry((kind, ident.code.clone()))
                        .or_insert_with(|| display.to_owned());
                    names
                        .by_code
                        .entry(ident.code)
                        .or_insert_with(|| display.to_owned());
                }
            }
            Err(Error::NotFound | Error::Forbidden | Error::Invalid) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(names)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LocationNames(HashMap<(i64, String), String>);

impl LocationNames {
    pub(crate) fn display<'a>(&'a self, company_id: i64, code: &'a str) -> &'a str {
        let key = (company_id, code.trim().to_uppercase());
        self.0
            .get(&key)
            .map(String::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(code)
    }

    /// Labels for a list query. Codes are already upper case.
    pub(crate) fn labels(&self) -> Value {
        Value::Array(
            self.0
                .iter()
                .map(|((company, code), name)| {
                    json!({"company": company, "code": code, "label": name})
                })
                .collect(),
        )
    }

    pub(crate) fn for_company(&self, company_id: i64) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .0
            .iter()
            .filter(|((cid, _), _)| *cid == company_id)
            .map(|((_, code), name)| (code.clone(), name.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

pub(crate) async fn resolve_locations(
    registry: &Registry,
    db: &mut Db,
    scope: &Scope,
    companies: &[i64],
) -> LocationNames {
    let unique: BTreeSet<i64> = companies.iter().copied().filter(|id| *id > 0).collect();
    if unique.is_empty() {
        return LocationNames::default();
    }
    let mut map = HashMap::new();
    for company_id in unique {
        let input = json!({
            "company_id": company_id,
            "limit": FACTORY_LOCATION_LIMIT,
        });
        let Ok(value) = registry
            .read(db, scope, FACTORY_LOCATION_LIST, &input)
            .await
        else {
            continue;
        };
        let Some(items) = value.get("result").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let code = item
                .get("code")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !code.is_empty() && !name.is_empty() {
                map.insert((company_id, code.to_uppercase()), name.to_owned());
            }
        }
    }
    LocationNames(map)
}
