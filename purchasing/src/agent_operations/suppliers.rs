//! Reviewed supplier and tax-code operations. The browser forms and AI Connect
//! both commit through these handlers, which call the private supplier and
//! tax-code writes on the plan's transaction.
use super::support::{company_write, db, id, review, sql_refusal};
use crate::agent_handler;
use crate::tax_codes::{self};
use crate::vendor_rights::{self, Adding};
use crate::{
    suppliers, NewSupplier, NewTaxCode, Supplier, SupplierChanges, TaxCode, TaxCodeChanges,
    CONFIGURE,
};
use bilibi_agent_api::{json::Output, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const CREATE: &str = "supply_chain.purchasing.supplier.create";
pub(crate) const UPDATE: &str = "supply_chain.purchasing.supplier.update";
pub(crate) const TAX_CREATE: &str = "supply_chain.purchasing.tax_code.create";
pub(crate) const TAX_UPDATE: &str = "supply_chain.purchasing.tax_code.update";

pub(super) fn supplier_record(supplier: &Supplier) -> Value {
    json!({
        "id": supplier.id, "code": supplier.code, "name": supplier.name,
        "contact_name": supplier.contact_name, "email": supplier.email,
        "location": suppliers::location(supplier), "active": supplier.active,
        "party_kind": supplier.party_kind, "party_id": supplier.party_id,
    })
}

fn tax_record(tax_code: TaxCode) -> Value {
    json!({
        "id": tax_code.id, "code": tax_code.code, "name": tax_code.name,
        "rate": tax_code.rate.normalize().to_string(), "active": tax_code.active,
    })
}

fn new_supplier(input: &Value) -> NewSupplier {
    let text = |field| bilibi_agent_api::text_field(input, field);
    NewSupplier {
        code: text("code"),
        name: text("name"),
        contact_name: text("contact_name"),
        email: text("email"),
        phone: text("phone"),
        address_line1: text("address_line1"),
        address_line2: text("address_line2"),
        address_line3: text("address_line3"),
        locality: text("locality"),
        postcode: text("postcode"),
        country_iso: text("country_iso"),
        admin1_code: text("admin1_code"),
        active: true,
    }
}

fn new_tax_code(input: &Value) -> NewTaxCode {
    NewTaxCode {
        code: bilibi_agent_api::text_field(input, "code"),
        name: bilibi_agent_api::text_field(input, "name"),
        rate: bilibi_agent_api::text_field(input, "rate"),
        active: true,
    }
}

async fn preview_supplier_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(
        client,
        scope,
        input,
        crate::MANAGE_SUPPLIERS,
        "Add supplier",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let supplier = new_supplier(input);
    let prepared = if let Some(tx) = client.transaction() {
        vendor_rights::check(tx, scope, Adding::Supplier).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        vendor_rights::check(sql, scope, Adding::Supplier).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    let prepared = if let Some(tx) = client.transaction() {
        suppliers::prepare_create(tx, company_id, &supplier).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        suppliers::prepare_create(sql, company_id, &supplier).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    review["code"] = json!(bilibi_agent_api::text_field(input, "code"));
    review["name"] = json!(bilibi_agent_api::text_field(input, "name"));
    Ok(review)
}

async fn commit_supplier_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let supplier = new_supplier(input);
    company_write!(
        tx,
        scope,
        company_id,
        crate::MANAGE_SUPPLIERS,
        suppliers::create(
            tx,
            scope,
            super::parties()?,
            super::events()?,
            scope.tenant(),
            company_id,
            &supplier,
        ),
        |supplier| supplier_record(&supplier)
    )
}

async fn preview_supplier_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(
        client,
        scope,
        input,
        crate::MANAGE_SUPPLIERS,
        "Change supplier",
    )
    .await?;
    let company_id = id(input, "company_id")?;
    let supplier_id = id(input, "supplier_id")?;
    let changes = supplier_changes(input)?;
    let parties = super::parties()?;
    let tenant = scope.tenant();
    let (prepared, orders) = if let Some(tx) = client.transaction() {
        (
            suppliers::prepare_update(tx, scope, parties, company_id, supplier_id, &changes).await,
            suppliers::open_order_ids(tx, tenant, company_id, supplier_id).await,
        )
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        (
            suppliers::prepare_update(sql, scope, parties, company_id, supplier_id, &changes).await,
            suppliers::open_order_ids(sql, tenant, company_id, supplier_id).await,
        )
    };
    let update = sql_refusal(scope, prepared.map_err(db)?)?;
    review["supplier_id"] = json!(supplier_id);
    if let Some(email) = &changes.email {
        check_email(input, update.previous_email())?;
        review["email"] = json!(email);
    }
    if let Some(active) = changes.active {
        review["active"] = json!(active);
    }
    if let Some(party) = update.link {
        review["link"] = json!({
            "party_kind": party.kind, "party_id": party.id, "name": party.name,
            "open_order_ids": orders.map_err(db)?,
        });
        if let Some((supplier_id, code)) = party.holder {
            review["link"]["deactivates"] = json!({"supplier_id": supplier_id, "code": code});
        }
    }
    Ok(review)
}

async fn commit_supplier_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let supplier_id = id(input, "supplier_id")?;
    let changes = supplier_changes(input)?;
    if changes.email.is_some() {
        if !super::guard::open(tx, scope, company_id, crate::MANAGE_SUPPLIERS)
            .await
            .map_err(db)?
        {
            return Err(super::support::archived());
        }
        let supplier = suppliers::get(tx.sql(), scope.tenant(), company_id, supplier_id)
            .await
            .map_err(db)?
            .ok_or(bilibi_agent_api::Error::NotFound)?;
        check_email(input, supplier.email.as_deref())?;
    }
    company_write!(
        tx,
        scope,
        company_id,
        crate::MANAGE_SUPPLIERS,
        suppliers::update(
            tx,
            scope,
            super::parties()?,
            super::events()?,
            company_id,
            supplier_id,
            &changes,
        ),
        |supplier| supplier_record(&supplier)
    )
}

fn check_email(input: &Value, previous: Option<&str>) -> Result<()> {
    if input["expected_email"].as_str() != Some(previous.unwrap_or_default()) {
        return Err(db(bilibi_database::Error::Conflict));
    }
    Ok(())
}

fn supplier_changes(input: &Value) -> Result<SupplierChanges> {
    if let Some(email) = input.get("email") {
        if let Some(other) = ["active", "expected_active", "party_kind", "party_id"]
            .into_iter()
            .find(|field| input.get(*field).is_some())
        {
            return Err(bilibi_agent_api::invalid(
                other,
                "Change the email on its own, then make the other change.",
            ));
        }
        let email = bilibi_mail::Address::new(None, email.as_str().unwrap_or_default())
            .map_err(|_| {
                bilibi_agent_api::invalid("email", "Enter a valid supplier email address.")
            })?
            .email;
        return Ok(SupplierChanges {
            email: Some(email),
            ..SupplierChanges::default()
        });
    }
    let linking = input.get("party_kind").is_some() || input.get("party_id").is_some();
    let party = if linking {
        let kind = input["party_kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "company" | "person"))
            .ok_or_else(|| bilibi_agent_api::invalid("party_kind", "is invalid"))?;
        Some((kind.to_owned(), id(input, "party_id")?))
    } else {
        None
    };
    let active = if linking && input.get("active").is_none() {
        None
    } else {
        Some(active(input)?)
    };
    Ok(SupplierChanges {
        active,
        expected_active: expected_active(input)?,
        party,
        ..SupplierChanges::default()
    })
}

async fn preview_tax_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(client, scope, input, CONFIGURE, "Add tax code").await?;
    let company_id = id(input, "company_id")?;
    let tax_code = new_tax_code(input);
    let prepared = if let Some(tx) = client.transaction() {
        tax_codes::prepare_create(tx, company_id, &tax_code).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        tax_codes::prepare_create(sql, company_id, &tax_code).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    review["code"] = json!(bilibi_agent_api::text_field(input, "code"));
    review["name"] = json!(bilibi_agent_api::text_field(input, "name"));
    review["rate"] = json!(bilibi_agent_api::text_field(input, "rate"));
    Ok(review)
}

async fn commit_tax_create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let tax_code = new_tax_code(input);
    company_write!(
        tx,
        scope,
        company_id,
        CONFIGURE,
        tax_codes::create(tx, scope.tenant(), company_id, &tax_code),
        tax_record
    )
}

async fn preview_tax_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(client, scope, input, CONFIGURE, "Change tax code").await?;
    let company_id = id(input, "company_id")?;
    let tax_code_id = id(input, "tax_code_id")?;
    let active = active(input)?;
    let changes = TaxCodeChanges {
        active: Some(active),
        expected_active: expected_active(input)?,
        ..TaxCodeChanges::default()
    };
    let prepared = if let Some(tx) = client.transaction() {
        tax_codes::prepare_update(tx, scope.tenant(), company_id, tax_code_id, &changes).await
    } else {
        let sql = client.sql_client().await.map_err(db)?;
        tax_codes::prepare_update(sql, scope.tenant(), company_id, tax_code_id, &changes).await
    }
    .map_err(db)?;
    sql_refusal(scope, prepared)?;
    review["tax_code_id"] = json!(tax_code_id);
    review["active"] = json!(active);
    Ok(review)
}

async fn commit_tax_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let tax_code_id = id(input, "tax_code_id")?;
    let changes = TaxCodeChanges {
        active: Some(active(input)?),
        expected_active: expected_active(input)?,
        ..TaxCodeChanges::default()
    };
    company_write!(
        tx,
        scope,
        company_id,
        CONFIGURE,
        tax_codes::update(tx, scope.tenant(), company_id, tax_code_id, &changes),
        tax_record
    )
}

agent_handler!(
    SupplierCreate,
    preview_supplier_create,
    commit_supplier_create
);
agent_handler!(
    SupplierUpdate,
    preview_supplier_update,
    commit_supplier_update
);
agent_handler!(TaxCreate, preview_tax_create, commit_tax_create);
agent_handler!(TaxUpdate, preview_tax_update, commit_tax_update);
pub(crate) static SUPPLIER_CREATE: SupplierCreate = SupplierCreate;
pub(crate) static SUPPLIER_UPDATE: SupplierUpdate = SupplierUpdate;
pub(crate) static TAX_CREATE_OP: TaxCreate = TaxCreate;
pub(crate) static TAX_UPDATE_OP: TaxUpdate = TaxUpdate;

fn text_prop() -> Value {
    json!({"type":"string"})
}

pub(crate) fn supplier_create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","code","name"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code": text_prop(), "name": text_prop(),
        "contact_name": text_prop(), "email": text_prop(), "phone": text_prop(),
        "address_line1": text_prop(), "address_line2": text_prop(), "address_line3": text_prop(),
        "locality": text_prop(), "postcode": text_prop(), "country_iso": text_prop(),
        "admin1_code": text_prop()
    }})
}

pub(crate) fn supplier_update_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","supplier_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "active":{"type":"boolean","description":"Required unless linking or changing email."},
        "expected_active":{"type":"boolean","description":"Optional. The active value last seen; the change is refused if the supplier no longer has it."},
        "email":{"type":"string","maxLength":255,"description":"New supplier email. Send it with expected_email and no other change."},
        "expected_email":{"type":"string","description":"Current supplier email or an empty string if missing."},
        "party_kind":{"type":"string","enum":["company","person"],"description":"Link an unlinked supplier; send with party_id."},
        "party_id":{"type":"integer","minimum":1,"description":"A current Core vendor of this company. A supplier with no records that holds it is deactivated and gives it up."}
    }})
}

pub(crate) fn tax_create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","code","name","rate"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code": text_prop(), "name": text_prop(), "rate": text_prop()
    }})
}

pub(crate) fn tax_update_schema() -> Value {
    toggle_schema("tax_code_id")
}

fn toggle_schema(field: &str) -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id",field,"active"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        (field):{"type":"integer","minimum":1},
        "active":{"type":"boolean"},
        "expected_active":{"type":"boolean","description":"Optional. The active value last seen; the change is refused if the tax code no longer has it."}
    }})
}

/// The optional `active` the caller last saw.
fn expected_active(input: &Value) -> Result<Option<bool>> {
    input
        .get("expected_active")
        .map(|shown| {
            shown
                .as_bool()
                .ok_or_else(|| bilibi_agent_api::invalid("expected_active", "is invalid"))
        })
        .transpose()
}

fn active(input: &Value) -> Result<bool> {
    input["active"]
        .as_bool()
        .ok_or_else(|| bilibi_agent_api::invalid("active", "is invalid"))
}
