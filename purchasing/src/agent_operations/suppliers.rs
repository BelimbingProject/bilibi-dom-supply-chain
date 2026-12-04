//! Reviewed supplier and tax-code operations. The browser forms and AI Connect
//! both commit through these handlers, which call the private supplier and
//! tax-code writes on the plan's transaction.
use super::support::{company_write, id, review};
use crate::agent_handler;
use crate::tax_codes::{self};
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

fn supplier_record(supplier: Supplier) -> Value {
    json!({
        "id": supplier.id, "code": supplier.code, "name": supplier.name,
        "contact_name": supplier.contact_name, "email": supplier.email, "phone": supplier.phone,
        "address_line1": supplier.address_line1, "address_line2": supplier.address_line2,
        "address_line3": supplier.address_line3, "locality": supplier.locality,
        "postcode": supplier.postcode, "country_iso": supplier.country_iso,
        "admin1_code": supplier.admin1_code, "active": supplier.active,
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
        active: input["active"].as_bool().unwrap_or(true),
    }
}

fn supplier_changes(input: &Value) -> SupplierChanges {
    let text = |field| {
        input
            .get(field)
            .filter(|value| !value.is_null())
            .map(|_| bilibi_agent_api::text_field(input, field))
    };
    SupplierChanges {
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
        active: input["active"].as_bool(),
    }
}

fn new_tax_code(input: &Value) -> NewTaxCode {
    NewTaxCode {
        code: bilibi_agent_api::text_field(input, "code"),
        name: bilibi_agent_api::text_field(input, "name"),
        rate: bilibi_agent_api::text_field(input, "rate"),
        active: input["active"].as_bool().unwrap_or(true),
    }
}

fn tax_changes(input: &Value) -> TaxCodeChanges {
    TaxCodeChanges {
        name: input
            .get("name")
            .filter(|value| !value.is_null())
            .map(|_| bilibi_agent_api::text_field(input, "name")),
        rate: input
            .get("rate")
            .filter(|value| !value.is_null())
            .map(|_| bilibi_agent_api::text_field(input, "rate")),
        active: input["active"].as_bool(),
    }
}

async fn preview_supplier_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(client, scope, input, CONFIGURE, "Add supplier").await?;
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
        CONFIGURE,
        suppliers::create(tx, scope.tenant(), company_id, &supplier),
        supplier_record
    )
}

async fn preview_supplier_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(client, scope, input, CONFIGURE, "Change supplier").await?;
    review["supplier_id"] = json!(id(input, "supplier_id")?);
    if let Some(active) = input["active"].as_bool() {
        review["active"] = json!(active);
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
    let changes = supplier_changes(input);
    company_write!(
        tx,
        scope,
        company_id,
        CONFIGURE,
        suppliers::update(tx, scope.tenant(), company_id, supplier_id, &changes),
        supplier_record
    )
}

async fn preview_tax_create(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let mut review = review(client, scope, input, CONFIGURE, "Add tax code").await?;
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
    review["tax_code_id"] = json!(id(input, "tax_code_id")?);
    if let Some(active) = input["active"].as_bool() {
        review["active"] = json!(active);
    }
    Ok(review)
}

async fn commit_tax_update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Output> {
    let company_id = id(input, "company_id")?;
    let tax_code_id = id(input, "tax_code_id")?;
    let changes = tax_changes(input);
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
        "admin1_code": text_prop(), "active":{"type":"boolean"}
    }})
}

pub(crate) fn supplier_update_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","supplier_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "supplier_id":{"type":"integer","minimum":1},
        "name": text_prop(), "contact_name": text_prop(), "email": text_prop(),
        "phone": text_prop(), "address_line1": text_prop(), "address_line2": text_prop(),
        "address_line3": text_prop(), "locality": text_prop(), "postcode": text_prop(),
        "country_iso": text_prop(), "admin1_code": text_prop(), "active":{"type":"boolean"}
    }})
}

pub(crate) fn tax_create_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","code","name","rate"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code": text_prop(), "name": text_prop(), "rate": text_prop(), "active":{"type":"boolean"}
    }})
}

pub(crate) fn tax_update_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","tax_code_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "tax_code_id":{"type":"integer","minimum":1},
        "name": text_prop(), "rate": text_prop(), "active":{"type":"boolean"}
    }})
}
