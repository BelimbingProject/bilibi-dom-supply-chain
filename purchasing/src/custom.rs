//! Opt-in tenant custom values on purchase requests and purchase orders.
//! Definitions stay in `base/custom_fields`; this module stores the values
//! and offers them to Grid, reports and search.
use crate::FieldError;
use bilibi_custom_fields::{CustomFields, Definition, Kind};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_grid::{Field, FieldType, GridContribution, Source, TableDecl};
use bilibi_tenancy::Scope;
use bilibi_ui::{Html, InputKind, MultiSelect};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

pub(crate) const REQUEST: &str = "purchase_request";
pub(crate) const ORDER: &str = "purchase_order";
const ORDER_TABLE: &str = "supply_chain_rule_orders";
const REQUEST_TABLE: &str = "supply_chain_purchasing_requests";

static FIELDS: OnceLock<Arc<CustomFields>> = OnceLock::new();

pub(crate) fn bind(fields: Arc<CustomFields>) -> bilibi_module_registry::Result<()> {
    if FIELDS.get().is_some() {
        return Ok(());
    }
    FIELDS.set(fields).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate purchasing custom fields".into())
    })
}

pub(crate) fn service() -> Result<&'static CustomFields> {
    FIELDS.get().map(AsRef::as_ref).ok_or(Error::Internal)
}

pub(crate) fn object(value: Value) -> Result<Map<String, Value>> {
    value.as_object().cloned().ok_or(Error::Internal)
}

fn merge(current: &Map<String, Value>, stored: &Map<String, Value>) -> Map<String, Value> {
    let mut next = current.clone();
    for (key, value) in stored {
        if value.is_null() {
            next.remove(key);
        } else {
            next.insert(key.clone(), value.clone());
        }
    }
    next
}

/// Checks `patch` and returns the object to store. An empty patch keeps
/// `current`. Pass `lock` when inside a write transaction so changed pick-list
/// codes are held `FOR SHARE`.
pub(crate) async fn check_store(
    client: &dyn bilibi_tenancy::ReadClient,
    lock: Option<&tokio_postgres::Transaction<'_>>,
    scope: &Scope,
    record_type: &str,
    patch: &Map<String, Value>,
    current: &Map<String, Value>,
) -> Result<std::result::Result<Value, Vec<FieldError>>> {
    if patch.is_empty() {
        return Ok(Ok(Value::Object(current.clone())));
    }
    let result = match lock {
        Some(sql) => {
            service()?
                .validate_locked(sql, scope, record_type, patch, current)
                .await?
        }
        None => {
            service()?
                .validate(client, scope, record_type, patch, current)
                .await?
        }
    };
    let stored = match result {
        Ok(stored) => stored,
        Err(errors) => {
            // Only name fields this reader can see, using this operation's connection.
            let visible = service()?.active(client, scope, record_type).await?;
            return Ok(Err(errors
                .into_iter()
                .map(|error| {
                    let label = visible
                        .iter()
                        .find(|field| field.key == error.field)
                        .map_or("Custom field", |field| field.label.as_str());
                    let message = if error.message.ends_with(['.', '!', '?']) {
                        format!("{label}: {}", error.message)
                    } else {
                        format!("{label} {}.", error.message)
                    };
                    FieldError::new("custom_fields", message)
                })
                .collect()));
        }
    };
    Ok(Ok(Value::Object(merge(current, &stored))))
}

/// Checks `patch` on the write transaction and returns the object to store.
/// An empty patch keeps `current`.
pub(crate) async fn store(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    record_type: &str,
    patch: &Map<String, Value>,
    current: &Map<String, Value>,
) -> Result<std::result::Result<Value, Vec<FieldError>>> {
    check_store(tx.sql(), Some(tx.sql()), scope, record_type, patch, current).await
}

pub(crate) async fn labelled(
    db: &bilibi_database::Db,
    scope: &Scope,
    record_type: &str,
    values: &Map<String, Value>,
) -> Result<String> {
    let definitions = definitions(db, scope, record_type).await?;
    let text = inline(values, &definitions);
    Ok(if text.is_empty() { "—".into() } else { text })
}

pub(crate) fn inline(values: &Map<String, Value>, definitions: &[Definition]) -> String {
    values
        .iter()
        .map(|(key, value)| {
            let name = definitions
                .iter()
                .find(|definition| definition.key == *key)
                .map_or(key.as_str(), |definition| definition.label.as_str());
            format!("{name}: {}", shown(value))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn kind_hint(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "Free text stored on this record.",
        Kind::Number => "A number, kept exactly as typed.",
        Kind::Date => "A calendar date.",
        Kind::Choice => "One code from this field's pick-list.",
        Kind::Boolean => "On or off. Leave it off to store nothing.",
        Kind::LongText => "A longer note stored on this record.",
        Kind::Link => "An absolute http or https address.",
        Kind::Phone => "A phone number.",
        Kind::Email => "An email address.",
        Kind::Choices => "Choose one or more options from this field's pick-list.",
        Kind::Reference => "The id of the record this field points at.",
    }
}

/// Captures prefixed form fields from a live event payload. Array fields
/// (`prefix...[]`, such as `MultiSelect`) are stored under the stripped key
/// joined by commas with the empty hidden sentinel removed.
pub(crate) fn capture_form(payload: &Value, prefix: &str) -> HashMap<String, String> {
    payload
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.starts_with(prefix))
        .filter_map(|(key, value)| {
            // The write validates codepoint limits. Dropping a long field here
            // would silently save an absent justification or line instead.
            if let Some(stripped) = key.strip_suffix("[]") {
                let items = value.as_array()?;
                let joined = items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|code| !code.is_empty())
                    .collect::<Vec<_>>()
                    .join(",");
                Some((stripped.to_owned(), joined))
            } else {
                let text = value.as_str()?;
                Some((key.clone(), text.to_owned()))
            }
        })
        .collect()
}

/// The tenant's active fields as form controls. `form` is the form prefix
/// (`request` or `order`); posted keys are `{form}[cf_{key}]`.
pub(crate) async fn controls(
    db: &bilibi_database::Db,
    scope: &Scope,
    form: &str,
    posted: &HashMap<String, String>,
    definitions: &[Definition],
) -> Result<Vec<Html>> {
    let needs_choices = definitions
        .iter()
        .any(|definition| matches!(definition.kind, Kind::Choice | Kind::Choices));
    let client = if needs_choices {
        Some(db.get().await?)
    } else {
        None
    };
    let mut controls = Vec::with_capacity(definitions.len());
    for definition in definitions {
        let name = format!("cf_{}", definition.key);
        let posted_key = format!("{form}[{name}]");
        let value = posted.get(&posted_key).cloned().unwrap_or_default();
        let hint = definition
            .help
            .clone()
            .filter(|help| !help.trim().is_empty())
            .unwrap_or_else(|| kind_hint(definition.kind).to_owned());
        if definition.kind == Kind::Choices {
            let parent = definition
                .parent_field
                .as_deref()
                .and_then(|key| posted.get(&format!("{form}[cf_{key}]")))
                .map(String::as_str)
                .filter(|code| !code.is_empty());
            let connection = client.ok_or(Error::Internal)?;
            let options = service()?
                .choice_options(&**connection, scope, definition, &[], parent)
                .await?;
            let mut codes: Vec<String> = value
                .split(',')
                .map(str::trim)
                .filter(|code| !code.is_empty())
                .map(str::to_owned)
                .collect();
            codes.retain(|code| options.iter().any(|option| &option.value == code));
            let select = MultiSelect::in_form(form, &name)
                .label(&definition.label)
                .hint(hint)
                .options(options)
                .values(codes)
                .wrap_chips();
            controls.push(Html::render(&select).map_err(|_| Error::Internal)?);
            continue;
        }
        let mut control = bilibi_ui::Field::in_form(form, &name)
            .label(definition.label.clone())
            .hint(hint)
            .value(value.clone());
        control = match definition.kind {
            Kind::Date => control.kind(InputKind::Date),
            Kind::LongText => control.kind(InputKind::Textarea),
            Kind::Link => control.kind(InputKind::Url),
            Kind::Phone => control.kind(InputKind::Tel),
            Kind::Email => control.kind(InputKind::Email),
            Kind::Number => control.attr("inputmode", "decimal"),
            Kind::Boolean => control.kind(InputKind::Switch),
            Kind::Choice => {
                let held: Vec<&str> = if value.is_empty() {
                    vec![]
                } else {
                    vec![value.as_str()]
                };
                // A dependent field offers only the choices under the
                // controlling field's value on this form.
                let parent = definition
                    .parent_field
                    .as_deref()
                    .and_then(|key| posted.get(&format!("{form}[cf_{key}]")))
                    .map(String::as_str)
                    .filter(|code| !code.is_empty());
                let connection = client.ok_or(Error::Internal)?;
                let options = service()?
                    .choice_options(&**connection, scope, definition, &held, parent)
                    .await?;
                control
                    .kind(InputKind::Select)
                    .prompt("Not set")
                    .options(options)
            }
            Kind::Choices | Kind::Text | Kind::Reference => control,
        };
        controls.push(Html::render(&control).map_err(|_| Error::Internal)?);
    }
    Ok(controls)
}

/// Request-field controls when the account can manage requests, otherwise none.
pub(crate) async fn request_form(
    db: &bilibi_database::Db,
    scope: &Scope,
    can_manage: bool,
    posted: &HashMap<String, String>,
) -> Result<(Vec<Definition>, Vec<Html>)> {
    let definitions = if can_manage {
        definitions(db, scope, REQUEST).await?
    } else {
        Vec::new()
    };
    let controls = controls(db, scope, "request", posted, &definitions).await?;
    Ok((definitions, controls))
}

/// Pre-populates form values for active custom fields from a stored JSON map.
pub(crate) fn fill_form(
    values: &Map<String, Value>,
    form: &str,
    definitions: &[Definition],
    target: &mut HashMap<String, String>,
) {
    for definition in definitions {
        let key = format!("{form}[cf_{}]", definition.key);
        let text = match values.get(&definition.key) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            Some(Value::Bool(flag)) => flag.to_string(),
            Some(Value::Number(number)) => number.to_string(),
            _ => String::new(),
        };
        if !text.is_empty() {
            target.insert(key, text);
        }
    }
}

/// The patch a form posted for the active fields. Empty text clears a key.
pub(crate) fn patch(
    posted: &HashMap<String, String>,
    form: &str,
    definitions: &[Definition],
) -> Map<String, Value> {
    let mut patch = Map::new();
    for definition in definitions {
        let key = format!("{form}[cf_{}]", definition.key);
        let Some(text) = posted.get(&key) else {
            continue;
        };
        let value = if text.trim().is_empty() {
            Value::Null
        } else if definition.kind == Kind::Choices {
            bilibi_custom_fields::codes_value(text.split(',').map(str::trim))
        } else {
            Value::String(text.trim().to_owned())
        };
        patch.insert(definition.key.clone(), value);
    }
    patch
}

pub(crate) async fn definitions(
    db: &bilibi_database::Db,
    scope: &Scope,
    record_type: &str,
) -> Result<Vec<Definition>> {
    let client = db.get().await?;
    service()?
        .active(&**client, scope, record_type)
        .await
        .or_else(|error| match error {
            Error::Forbidden | Error::NotFound => Ok(Vec::new()),
            other => Err(other),
        })
}

static REQUEST_GRID: GridContribution = GridContribution {
    tables: &[TableDecl::new(
        REQUEST_TABLE,
        "Purchase requests",
        crate::VIEW,
        Source::company(
            "SELECT id, company_id, request_number::text AS label, title, status, custom_fields, custom_search_vector, search_vector FROM supply_chain_purchasing_requests WHERE tenant_id=$1 AND company_id=$3 AND ($2::bigint=0 OR company_id IN (SELECT d.company_id FROM user_desks d JOIN users u ON u.tenant_id=d.tenant_id AND u.id=d.user_id WHERE d.tenant_id=$1 AND u.id=$2 AND u.kind='staff' AND u.deleted_at IS NULL))",
        ),
        "id",
        &[
            Field::new("id", "ID", FieldType::Integer).protected(),
            Field::new("company_id", "Company ID", FieldType::Integer).protected(),
            Field::new("label", "Number", FieldType::String).protected(),
            Field::new("title", "Title", FieldType::String).protected(),
            Field::new("status", "Status", FieldType::String).protected(),
            Field::new("custom_fields", "Custom fields", FieldType::String).hidden(),
            Field::new("custom_search_vector", "Custom search terms", FieldType::String).hidden(),
            Field::new("search_vector", "Search terms", FieldType::String).hidden(),
        ],
    )
    .label_field("title")
    .record_types(&[REQUEST])
    .list_address("/supply-chain/purchase-requests")],
    record_fields: &[],
    links: &[],
};
bilibi_grid::contribute!(
    "supply_chain/purchasing",
    "supply_chain/purchasing.requests.grid",
    &REQUEST_GRID
);

static REQUEST_SEARCH: bilibi_search::Searchable = bilibi_search::Searchable::new(
    REQUEST_TABLE,
    "title",
    "search_vector",
    "/supply-chain/purchase-requests/{id}",
)
.custom("custom_search_vector")
.state("status", &["cancelled", "rejected"]);
bilibi_search::contribute!(
    "supply_chain/purchasing",
    "supply_chain/purchasing.requests.search",
    &REQUEST_SEARCH
);

static ORDER_SEARCH: bilibi_search::Searchable = bilibi_search::Searchable::new(
    ORDER_TABLE,
    "label",
    "search_vector",
    "/supply-chain/purchase-orders/{id}",
)
.custom("custom_search_vector")
.state("status", &["cancelled"]);
bilibi_search::contribute!(
    "supply_chain/purchasing",
    "supply_chain/purchasing.orders.search",
    &ORDER_SEARCH
);

inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_custom_fields::RECORD_TYPES,
        REQUEST,
        bilibi_module_registry::Provenance { module: crate::MODULE, source: file!(), line: line!() },
        &bilibi_custom_fields::RecordType { id: REQUEST, label: "Purchase requests" },
    )
}
inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_custom_fields::RECORD_TYPES,
        ORDER,
        bilibi_module_registry::Provenance { module: crate::MODULE, source: file!(), line: line!() },
        &bilibi_custom_fields::RecordType { id: ORDER, label: "Purchase orders" },
    )
}
inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_custom_fields::GRID_SOURCES,
        REQUEST,
        bilibi_module_registry::Provenance { module: crate::MODULE, source: file!(), line: line!() },
        &bilibi_custom_fields::GridSource { record_type: REQUEST, table: REQUEST_TABLE, column: "custom_fields" },
    )
}
inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_custom_fields::GRID_SOURCES,
        ORDER,
        bilibi_module_registry::Provenance { module: crate::MODULE, source: file!(), line: line!() },
        &bilibi_custom_fields::GridSource { record_type: ORDER, table: ORDER_TABLE, column: "custom_fields" },
    )
}
