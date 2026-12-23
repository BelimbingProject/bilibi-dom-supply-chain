//! Purchase requests: Bilimbi's `Request` and `RequestLine` changeset rules,
//! the lifecycle (draft, submitted, approved, rejected, cancelled) and the
//! tables' SQL. Every creation and transition writes its history row in the
//! same mutation; the database refuses a commit without one, numbers the
//! requests without gaps, and freezes a request and its lines once it leaves
//! draft (migration 002). Private to the facade.
use crate::validate::{
    date, optional_currency, optional_non_negative, optional_text, quantity, reason, required_text,
    Checks, LINE_TOTAL_LIMIT,
};
use crate::{
    money, FieldError, NewRequest, NewRequestLine, Outcome, Refusal, Request, RequestChanges,
    RequestEvent, RequestLine, RequestQuery, RequestStatus,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalOutcome;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tokio_postgres::{types::ToSql, GenericClient, Row};

const COLUMNS: &str = "id,request_number,status,title,justification,to_char(needed_on,'YYYY-MM-DD'),created_by_user_id,created_by_impersonator_id,submitted_by_user_id,submitted_at,decided_by_user_id,decided_at,decision_reason,inserted_at,updated_at,custom_fields,currency_code,category,version,approval_request_id,company_id";
const LINE_COLUMNS: &str =
    "id,line_number,description,external_item_ref,quantity,unit,estimated_unit_price";
const EVENT_COLUMNS: &str =
    "id,from_status,to_status,actor_user_id,actor_impersonator_id,reason,occurred_at";

fn status(value: &str) -> Result<RequestStatus> {
    RequestStatus::parse(value).ok_or(Error::Internal)
}

fn from_row(row: &Row) -> Result<Request> {
    Ok(Request {
        id: row.try_get(0)?,
        request_number: row.try_get(1)?,
        status: status(row.try_get(2)?)?,
        title: row.try_get(3)?,
        justification: row.try_get(4)?,
        needed_on: row.try_get(5)?,
        currency_code: row.try_get(16)?,
        minor_units: money::DEFAULT_MINOR_UNITS,
        category: row.try_get(17)?,
        version: row.try_get(18)?,
        approval_request_id: row.try_get(19)?,
        created_by_user_id: row.try_get(6)?,
        created_by_impersonator_id: row.try_get(7)?,
        submitted_by_user_id: row.try_get(8)?,
        submitted_at: row.try_get(9)?,
        decided_by_user_id: row.try_get(10)?,
        decided_at: row.try_get(11)?,
        decision_reason: row.try_get(12)?,
        custom_fields: crate::custom::object(row.try_get(15)?)?,
        inserted_at: row.try_get(13)?,
        updated_at: row.try_get(14)?,
        company_id: row.try_get(20)?,
        lines: Vec::new(),
        events: Vec::new(),
    })
}

fn line_from_row(row: &Row) -> Result<RequestLine> {
    Ok(RequestLine {
        id: row.try_get(0)?,
        line_number: row.try_get(1)?,
        description: row.try_get(2)?,
        external_item_ref: row.try_get(3)?,
        quantity: row.try_get(4)?,
        unit: row.try_get(5)?,
        estimated_unit_price: row.try_get(6)?,
    })
}

fn event_from_row(row: &Row) -> Result<RequestEvent> {
    Ok(RequestEvent {
        id: row.try_get(0)?,
        from_status: row.try_get::<_, Option<&str>>(1)?.map(status).transpose()?,
        to_status: status(row.try_get(2)?)?,
        actor_user_id: row.try_get(3)?,
        actor_impersonator_id: row.try_get(4)?,
        reason: row.try_get(5)?,
        occurred_at: row.try_get(6)?,
    })
}

/// The audit view of a request header: its facts and decision, not its
/// bookkeeping stamps.
pub(crate) fn to_json(request: &Request) -> Value {
    json!({
        "id": request.id, "request_number": request.request_number,
        "status": request.status.as_str(), "title": request.title,
        "justification": request.justification, "needed_on": request.needed_on,
        "currency_code": request.currency_code, "category": request.category,
        "version": request.version, "approval_request_id": request.approval_request_id,
        "created_by_user_id": request.created_by_user_id,
        "created_by_impersonator_id": request.created_by_impersonator_id,
        "submitted_by_user_id": request.submitted_by_user_id,
        "decided_by_user_id": request.decided_by_user_id,
        "decision_reason": request.decision_reason,
        "custom_fields": request.custom_fields,
    })
}

pub(crate) fn line_json(request_id: i64, line: &RequestLine) -> Value {
    json!({
        "id": line.id, "request_id": request_id, "line_number": line.line_number,
        "description": line.description, "external_item_ref": line.external_item_ref,
        "quantity": line.quantity.to_string(), "unit": line.unit,
        "estimated_unit_price": line.estimated_unit_price.map(|p| p.to_string()),
    })
}

fn event_json(request_id: i64, event: &RequestEvent) -> Value {
    json!({
        "id": event.id, "request_id": request_id,
        "from_status": event.from_status.map(RequestStatus::as_str),
        "to_status": event.to_status.as_str(), "actor_user_id": event.actor_user_id,
        "actor_impersonator_id": event.actor_impersonator_id, "reason": event.reason,
    })
}

async fn lines(client: &(impl GenericClient + Sync), request_id: i64) -> Result<Vec<RequestLine>> {
    client
        .query(
            &format!("SELECT {LINE_COLUMNS} FROM supply_chain_purchasing_request_lines WHERE request_id=$1 ORDER BY line_number"),
            &[&request_id],
        )
        .await?
        .iter()
        .map(line_from_row)
        .collect()
}

async fn events(
    client: &(impl GenericClient + Sync),
    request_id: i64,
) -> Result<Vec<RequestEvent>> {
    client
        .query(
            &format!("SELECT {EVENT_COLUMNS} FROM supply_chain_purchasing_request_events WHERE request_id=$1 ORDER BY id"),
            &[&request_id],
        )
        .await?
        .iter()
        .map(event_from_row)
        .collect()
}

pub(crate) async fn list(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    query: RequestQuery,
) -> Result<Vec<Request>> {
    let status = query.status.map(RequestStatus::as_str);
    let mut requests = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_requests \
                 WHERE tenant_id=$1 AND company_id=$2 AND ($3::text IS NULL OR status=$3) \
                 ORDER BY request_number DESC LIMIT $4"
            ),
            &[&scope.tenant(), &company_id, &status, &query.limit],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    let ids: Vec<i64> = requests.iter().map(|request| request.id).collect();
    let rows = client
        .query(
            &format!("SELECT request_id,{LINE_COLUMNS} FROM supply_chain_purchasing_request_lines WHERE request_id = ANY($1) ORDER BY request_id,line_number"),
            &[&ids],
        )
        .await?;
    for row in &rows {
        let request_id: i64 = row.try_get(0)?;
        let line = RequestLine {
            id: row.try_get(1)?,
            line_number: row.try_get(2)?,
            description: row.try_get(3)?,
            external_item_ref: row.try_get(4)?,
            quantity: row.try_get(5)?,
            unit: row.try_get(6)?,
            estimated_unit_price: row.try_get(7)?,
        };
        if let Some(request) = requests.iter_mut().find(|request| request.id == request_id) {
            request.lines.push(line);
        }
    }
    money::price_requests(client, scope, &mut requests).await?;
    Ok(requests)
}

/// Requests in every positive `companies` id, newest first. An empty slice
/// reads nothing. Company 0 is never queried.
pub(crate) async fn list_in(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    query: RequestQuery,
) -> Result<Vec<Request>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let status = query.status.map(RequestStatus::as_str);
    let mut requests = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_requests \
                 WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0 \
                 AND ($3::text IS NULL OR status=$3) \
                 ORDER BY inserted_at DESC, id DESC LIMIT $4"
            ),
            &[&scope.tenant(), &companies, &status, &query.limit],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    let ids: Vec<i64> = requests.iter().map(|request| request.id).collect();
    if ids.is_empty() {
        return Ok(requests);
    }
    let rows = client
        .query(
            &format!("SELECT request_id,{LINE_COLUMNS} FROM supply_chain_purchasing_request_lines WHERE request_id = ANY($1) ORDER BY request_id,line_number"),
            &[&ids],
        )
        .await?;
    for row in &rows {
        let request_id: i64 = row.try_get(0)?;
        let line = RequestLine {
            id: row.try_get(1)?,
            line_number: row.try_get(2)?,
            description: row.try_get(3)?,
            external_item_ref: row.try_get(4)?,
            quantity: row.try_get(5)?,
            unit: row.try_get(6)?,
            estimated_unit_price: row.try_get(7)?,
        };
        if let Some(request) = requests.iter_mut().find(|request| request.id == request_id) {
            request.lines.push(line);
        }
    }
    money::price_requests(client, scope, &mut requests).await?;
    Ok(requests)
}

const REQUEST_COLUMNS: &str = "r.id,r.request_number,r.status,r.title,r.justification,to_char(r.needed_on,'YYYY-MM-DD'),r.created_by_user_id,r.created_by_impersonator_id,r.submitted_by_user_id,r.submitted_at,r.decided_by_user_id,r.decided_at,r.decision_reason,r.inserted_at,r.updated_at,r.custom_fields,r.currency_code,r.category,r.version,r.approval_request_id,r.company_id";

fn request_sort(browse: &crate::ListBrowse) -> String {
    let expr = match browse.sort.as_str() {
        "company" => "c.name",
        "title" => "r.title",
        "lines" => {
            "(SELECT count(*) FROM supply_chain_purchasing_request_lines l WHERE l.request_id=r.id)"
        }
        "needed_by" => "r.needed_on",
        "status" => "r.status",
        _ => "r.request_number",
    };
    crate::browse::order_sql(expr, browse.descending, "r.id DESC")
}

fn attach_lines(requests: &mut [Request], rows: &[Row]) -> Result<()> {
    for row in rows {
        let request_id: i64 = row.try_get(0)?;
        let line = RequestLine {
            id: row.try_get(1)?,
            line_number: row.try_get(2)?,
            description: row.try_get(3)?,
            external_item_ref: row.try_get(4)?,
            quantity: row.try_get(5)?,
            unit: row.try_get(6)?,
            estimated_unit_price: row.try_get(7)?,
        };
        if let Some(request) = requests.iter_mut().find(|request| request.id == request_id) {
            request.lines.push(line);
        }
    }
    Ok(())
}

pub(crate) async fn browse(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    companies: &[i64],
    status: Option<RequestStatus>,
    browse: &crate::ListBrowse,
) -> Result<crate::ListPage<Request>> {
    if companies.iter().any(|company| *company < 1) {
        return Err(Error::NotFound);
    }
    let (pattern, offset, limit) = crate::browse::prepare(browse)?;
    let status = status.map(RequestStatus::as_str);
    let from = r#"FROM supply_chain_purchasing_requests r
        LEFT JOIN companies c ON c.tenant_id=r.tenant_id AND c.id=r.company_id
        WHERE r.tenant_id=$1 AND r.company_id = ANY($2) AND r.company_id > 0
          AND ($3::text IS NULL OR r.status=$3)
          AND ($4::text IS NULL OR r.request_number::text ILIKE $4 ESCAPE '\'
               OR r.title ILIKE $4 ESCAPE '\'
               OR COALESCE(r.category, '') ILIKE $4 ESCAPE '\'
               OR EXISTS (
                    SELECT 1 FROM supply_chain_purchasing_request_lines l
                    WHERE l.request_id=r.id AND l.description ILIKE $4 ESCAPE '\'
               ))"#;
    let total: i64 = client
        .query_one(
            &format!("SELECT COUNT(*)::bigint {from}"),
            &[&scope.tenant(), &companies, &status, &pattern],
        )
        .await?
        .get(0);
    let mut requests = client
        .query(
            &format!(
                "SELECT {REQUEST_COLUMNS} {from} ORDER BY {} LIMIT $5 OFFSET $6",
                request_sort(browse)
            ),
            &[
                &scope.tenant(),
                &companies,
                &status,
                &pattern,
                &limit,
                &offset,
            ],
        )
        .await?
        .iter()
        .map(from_row)
        .collect::<Result<Vec<_>>>()?;
    let ids: Vec<i64> = requests.iter().map(|request| request.id).collect();
    if !ids.is_empty() {
        let rows = client
            .query(
                &format!("SELECT request_id,{LINE_COLUMNS} FROM supply_chain_purchasing_request_lines WHERE request_id = ANY($1) ORDER BY request_id,line_number"),
                &[&ids],
            )
            .await?;
        attach_lines(&mut requests, &rows)?;
        money::price_requests(client, scope, &mut requests).await?;
    }
    Ok(crate::ListPage {
        rows: requests,
        total,
    })
}

/// The header only, `FOR UPDATE` when `lock`: a write reads its request
/// locked, so a transition is judged on the status it will change.
async fn header(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    request_id: i64,
    lock: bool,
) -> Result<Option<Request>> {
    client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM supply_chain_purchasing_requests WHERE tenant_id=$1 AND company_id=$2 AND id=$3{}",
                if lock { " FOR UPDATE" } else { "" }
            ),
            &[&tenant, &company_id, &request_id],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

pub(crate) async fn get(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
) -> Result<Option<Request>> {
    let Some(mut request) = header(client, scope.tenant(), company_id, request_id, false).await?
    else {
        return Ok(None);
    };
    request.lines = lines(client, request.id).await?;
    request.events = events(client, request.id).await?;
    money::price_requests(client, scope, std::slice::from_mut(&mut request)).await?;
    Ok(Some(request))
}

/// Loads one request by tenant and ID (with its company ID and lines) for
/// Workflow's subject and approval adapters. An adapter that reads its amount
/// calls `money::price_requests` first.
pub(crate) async fn load_by_id(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    request_id: i64,
    lock: bool,
) -> Result<Option<(i64, Request)>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT company_id,{COLUMNS} FROM supply_chain_purchasing_requests \
                 WHERE tenant_id=$1 AND id=$2{}",
                if lock { " FOR UPDATE" } else { "" }
            ),
            &[&tenant, &request_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let company_id: i64 = row.try_get(0)?;
    let mut request = Request {
        id: row.try_get(1)?,
        request_number: row.try_get(2)?,
        status: status(row.try_get(3)?)?,
        title: row.try_get(4)?,
        justification: row.try_get(5)?,
        needed_on: row.try_get(6)?,
        created_by_user_id: row.try_get(7)?,
        created_by_impersonator_id: row.try_get(8)?,
        submitted_by_user_id: row.try_get(9)?,
        submitted_at: row.try_get(10)?,
        decided_by_user_id: row.try_get(11)?,
        decided_at: row.try_get(12)?,
        decision_reason: row.try_get(13)?,
        inserted_at: row.try_get(14)?,
        updated_at: row.try_get(15)?,
        custom_fields: crate::custom::object(row.try_get(16)?)?,
        currency_code: row.try_get(17)?,
        minor_units: money::DEFAULT_MINOR_UNITS,
        category: row.try_get(18)?,
        version: row.try_get(19)?,
        approval_request_id: row.try_get(20)?,
        company_id,
        lines: Vec::new(),
        events: Vec::new(),
    };
    request.lines = lines(client, request.id).await?;
    Ok(Some((company_id, request)))
}

/// The locked request with its lines, or the refusal a missing one is.
pub(crate) async fn locked(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
) -> Result<std::result::Result<Request, Refusal>> {
    load_request(tx.sql(), scope, company_id, request_id, true).await
}

async fn load_request(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    lock: bool,
) -> Result<std::result::Result<Request, Refusal>> {
    let Some(mut request) = header(client, scope.tenant(), company_id, request_id, lock).await?
    else {
        return Ok(Err(Refusal::RequestNotFound));
    };
    request.lines = lines(client, request.id).await?;
    money::price_requests(client, scope, std::slice::from_mut(&mut request)).await?;
    Ok(Ok(request))
}

fn require_status(
    request: &Request,
    allowed: &[RequestStatus],
    target: &'static str,
) -> std::result::Result<(), Refusal> {
    if allowed.contains(&request.status) {
        Ok(())
    } else {
        Err(Refusal::InvalidTransition {
            status: request.status.as_str(),
            target,
        })
    }
}

/// A request line as `RequestLine.changeset/2` accepts it.
#[derive(Default)]
struct ValidLine {
    description: String,
    external_item_ref: Option<String>,
    quantity: Decimal,
    unit: String,
    estimated_unit_price: Option<Decimal>,
}

fn validate_lines(checks: &mut Checks, lines: &[NewRequestLine]) -> Vec<ValidLine> {
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let number = index + 1;
            let qty = checks.take_line(number, quantity("quantity", &line.quantity));
            let estimated_unit_price = checks.take_line(
                number,
                optional_non_negative("estimated_unit_price", &line.estimated_unit_price),
            );
            if let Some(price) = estimated_unit_price {
                if qty
                    .checked_mul(price)
                    .is_none_or(|line_total| line_total >= LINE_TOTAL_LIMIT)
                {
                    checks.take_line(
                        number,
                        Err::<(), _>(FieldError::new(
                            "estimated_unit_price",
                            "makes the line total too large",
                        )),
                    );
                }
            }
            ValidLine {
                description: checks
                    .take_line(number, required_text("description", &line.description, 500)),
                external_item_ref: checks.take_line(
                    number,
                    optional_text("external_item_ref", &line.external_item_ref, 100),
                ),
                quantity: qty,
                unit: checks.take_line(number, required_text("unit", &line.unit, 20)),
                estimated_unit_price,
            }
        })
        .collect()
}

fn title(value: &str) -> std::result::Result<String, FieldError> {
    required_text("title", value, 200)
}

fn justification(value: &str) -> std::result::Result<Option<String>, FieldError> {
    optional_text("justification", value, 1000)
}

/// Who acts, from the sealed scope: the signed-in account and any
/// impersonating operator.
fn actor(scope: &Scope) -> (i64, Option<i64>) {
    (
        scope.user(),
        scope.impersonator().map(|operator| operator.user()),
    )
}

/// Inserts `lines` as the request's lines 1, 2, 3, ... and returns them
/// with their `Change`s.
async fn insert_lines(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    request_id: i64,
    valid: &[ValidLine],
    changes: &mut Vec<Change>,
) -> Result<Vec<RequestLine>> {
    let mut inserted = Vec::with_capacity(valid.len());
    for (index, line) in valid.iter().enumerate() {
        let number = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
        let row = sql
            .query_one(
                &format!(
                    "INSERT INTO supply_chain_purchasing_request_lines(tenant_id,company_id,request_id,line_number,description,external_item_ref,quantity,unit,estimated_unit_price) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING {LINE_COLUMNS}"
                ),
                &[
                    &tenant, &company_id, &request_id, &number, &line.description,
                    &line.external_item_ref, &line.quantity, &line.unit, &line.estimated_unit_price,
                ],
            )
            .await?;
        let line = line_from_row(&row)?;
        changes.push(Change {
            kind: "supply_chain.purchasing.request_line".into(),
            id: line.id,
            old: json!({}),
            new: line_json(request_id, &line),
        });
        inserted.push(line);
    }
    Ok(inserted)
}

/// Appends the history row for `request` having become its current status
/// from `from`; the database stamps its time with `clock_timestamp()`.
async fn insert_event(
    sql: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company_id: i64,
    request: &Request,
    from: Option<RequestStatus>,
    actor: (i64, Option<i64>),
    reason: Option<&str>,
) -> Result<Change> {
    let row = sql
        .query_one(
            &format!(
                "INSERT INTO supply_chain_purchasing_request_events(tenant_id,company_id,request_id,from_status,to_status,actor_user_id,actor_impersonator_id,reason) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {EVENT_COLUMNS}"
            ),
            &[
                &tenant, &company_id, &request.id, &from.map(RequestStatus::as_str),
                &request.status.as_str(), &actor.0, &actor.1, &reason,
            ],
        )
        .await?;
    let event = event_from_row(&row)?;
    Ok(Change {
        kind: "supply_chain.purchasing.request_event".into(),
        id: event.id,
        old: json!({}),
        new: event_json(request.id, &event),
    })
}

/// The saved request as `get` reads it inside the write's transaction, so
/// the caller sees its lines and history at once.
async fn saved(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
) -> Result<Outcome<Request>> {
    get(tx.sql(), scope, company_id, request_id)
        .await?
        .map(Outcome::Saved)
        .ok_or(Error::Internal)
}

pub(crate) struct PreparedRequest {
    title: String,
    justification: Option<String>,
    needed_on: Option<String>,
    currency_code: Option<String>,
    category: Option<String>,
    lines: Vec<ValidLine>,
    stored: serde_json::Value,
}

pub(crate) async fn prepare_create(
    client: &(impl GenericClient + Sync),
    lock: Option<&tokio_postgres::Transaction<'_>>,
    scope: &Scope,
    input: &NewRequest,
) -> Result<std::result::Result<PreparedRequest, Refusal>> {
    let mut checks = Checks::default();
    let title = checks.take(title(&input.title));
    let justification = checks.take(justification(&input.justification));
    let needed_on = checks.take(date("needed_on", &input.needed_on));
    let currency_code = checks.take(optional_currency("currency_code", &input.currency_code));
    let category = checks.take(optional_text("category", &input.category, 100));
    let valid_lines = validate_lines(&mut checks, &input.lines);
    let stored = match crate::custom::check_store(
        client,
        lock,
        scope,
        crate::custom::REQUEST,
        &input.custom_fields,
        &serde_json::Map::new(),
    )
    .await?
    {
        Ok(stored) => stored,
        Err(errors) => {
            for error in errors {
                checks.take(Err::<(), _>(error));
            }
            serde_json::Value::Object(serde_json::Map::new())
        }
    };
    if let Err(errors) = checks.finish() {
        return Ok(Err(Refusal::Invalid(errors)));
    }
    if let Some(code) = &currency_code {
        if let Err(refusal) =
            crate::request_approval::check_currency_read(client, scope, code).await?
        {
            return Ok(Err(Refusal::Invalid(vec![FieldError::new(
                "currency_code",
                refusal.message(),
            )])));
        }
    }
    Ok(Ok(PreparedRequest {
        title,
        justification,
        needed_on,
        currency_code,
        category,
        lines: valid_lines,
        stored,
    }))
}

pub(crate) async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &NewRequest,
) -> Result<Outcome<Request>> {
    let PreparedRequest {
        title,
        justification,
        needed_on,
        currency_code,
        category,
        lines: valid_lines,
        stored,
    } = match prepare_create(tx.sql(), Some(tx.sql()), scope, input).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    if let Some(code) = &currency_code {
        if let Err(refusal) = crate::request_approval::currencies()?
            .check(tx, scope, code)
            .await?
        {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                "currency_code",
                refusal.message(),
            )])));
        }
    }
    let tenant = scope.tenant();
    let actor = actor(scope);
    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                // The trigger numbers the request; the status defaults to draft.
                let row = sql
                    .query_one(
                        &format!(
                            "INSERT INTO supply_chain_purchasing_requests(tenant_id,company_id,title,justification,needed_on,currency_code,category,created_by_user_id,created_by_impersonator_id,custom_fields,inserted_at,updated_at) \
                             VALUES($1,$2,$3,$4,$5::text::date,$6,$7,$8,$9,$10,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') RETURNING {COLUMNS}"
                        ),
                        &[&tenant, &company_id, &title, &justification, &needed_on, &currency_code, &category, &actor.0, &actor.1, &stored],
                    )
                    .await?;
                let mut request = from_row(&row)?;
                let mut changes = Vec::new();
                request.lines =
                    insert_lines(sql, tenant, company_id, request.id, &valid_lines, &mut changes)
                        .await?;
                changes
                    .push(insert_event(sql, tenant, company_id, &request, None, actor, None).await?);
                changes.insert(
                    0,
                    Change {
                        kind: "supply_chain.purchasing.request".into(),
                        id: request.id,
                        old: json!({}),
                        new: to_json(&request),
                    },
                );
                Ok((request.id, changes))
            })
        })
        .await?;
    saved(tx, scope, company_id, id).await
}

pub(crate) async fn update(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    input: &RequestChanges,
) -> Result<Outcome<Request>> {
    let current = match locked(tx, scope, company_id, request_id).await? {
        Ok(request) => request,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    if let Err(refusal) = require_status(&current, &[RequestStatus::Draft], "draft") {
        return Ok(Outcome::Refused(refusal));
    }
    let mut checks = Checks::default();
    let mut next = current.clone();
    if let Some(value) = &input.title {
        next.title = checks.take(title(value));
    }
    if let Some(value) = &input.justification {
        next.justification = checks.take(justification(value));
    }
    if let Some(value) = &input.needed_on {
        next.needed_on = checks.take(date("needed_on", value));
    }
    if let Some(value) = &input.currency_code {
        next.currency_code = checks.take(optional_currency("currency_code", value));
    }
    if let Some(value) = &input.category {
        next.category = checks.take(optional_text("category", value, 100));
    }
    let valid_lines = input
        .lines
        .as_ref()
        .map(|lines| validate_lines(&mut checks, lines));
    let stored = match crate::custom::store(
        tx,
        scope,
        crate::custom::REQUEST,
        &input.custom_fields,
        &current.custom_fields,
    )
    .await?
    {
        Ok(stored) => stored,
        Err(errors) => {
            for error in errors {
                checks.take(Err::<(), _>(error));
            }
            serde_json::Value::Object(current.custom_fields.clone())
        }
    };
    if let Err(errors) = checks.finish() {
        return Ok(Outcome::Refused(Refusal::Invalid(errors)));
    }
    if let Some(code) = &next.currency_code {
        if next.currency_code != current.currency_code {
            if let Err(refusal) = crate::request_approval::currencies()?
                .check(tx, scope, code)
                .await?
            {
                return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                    "currency_code",
                    refusal.message(),
                )])));
            }
        }
    }
    let tenant = scope.tenant();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_requests SET title=$3,justification=$4,needed_on=$5::text::date,currency_code=$6,category=$7,custom_fields=$8,updated_at=now() AT TIME ZONE 'UTC' \
                         WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                    ),
                    &[&company_id, &current.id, &next.title, &next.justification, &next.needed_on, &next.currency_code, &next.category, &stored],
                )
                .await?;
            let updated = from_row(&row)?;
            let mut changes = vec![Change {
                kind: "supply_chain.purchasing.request".into(),
                id: updated.id,
                old: to_json(&current),
                new: to_json(&updated),
            }];
            if let Some(valid_lines) = valid_lines {
                // A draft's lines are replaced whole, as Bilimbi's
                // `replace_lines/4` deletes and inserts them.
                sql.execute(
                    "DELETE FROM supply_chain_purchasing_request_lines WHERE request_id=$1",
                    &[&current.id],
                )
                .await?;
                for line in &current.lines {
                    changes.push(Change {
                        kind: "supply_chain.purchasing.request_line".into(),
                        id: line.id,
                        old: line_json(current.id, line),
                        new: json!({}),
                    });
                }
                insert_lines(sql, tenant, company_id, current.id, &valid_lines, &mut changes)
                    .await?;
            }
            Ok(((), changes))
        })
    })
    .await?;
    saved(tx, scope, company_id, request_id).await
}

/// One status transition and its history row, in one mutation. `stamps`
/// names the lifecycle columns the target status sets: the submitter, or
/// the decider with the decision reason.
async fn transition(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    current: Request,
    to: RequestStatus,
    reason: Option<String>,
) -> Result<Outcome<Request>> {
    let tenant = scope.tenant();
    let actor = actor(scope);
    let stamps = match to {
        RequestStatus::Submitted => {
            ",submitted_by_user_id=$4,submitted_at=clock_timestamp() AT TIME ZONE 'UTC'"
        }
        RequestStatus::Approved | RequestStatus::Rejected => {
            ",decided_by_user_id=$4,decided_at=clock_timestamp() AT TIME ZONE 'UTC',decision_reason=$5,version=version+1"
        }
        RequestStatus::Draft => {
            ",submitted_by_user_id=NULL,submitted_at=NULL,approval_request_id=NULL,version=version+1"
        }
        RequestStatus::Cancelled => ",version=version+1",
    };
    let request_id = current.id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let status = to.as_str();
            let mut params: Vec<&(dyn ToSql + Sync)> = vec![&company_id, &current.id, &status];
            if stamps.contains("$4") {
                params.push(&actor.0);
            }
            if stamps.contains("$5") {
                params.push(&reason);
            }
            let row = sql
                .query_one(
                    &format!(
                        "UPDATE supply_chain_purchasing_requests SET status=$3{stamps},updated_at=now() AT TIME ZONE 'UTC' \
                         WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                    ),
                    &params,
                )
                .await?;
            let updated = from_row(&row)?;
            let mut changes = vec![Change {
                kind: "supply_chain.purchasing.request".into(),
                id: updated.id,
                old: to_json(&current),
                new: to_json(&updated),
            }];
            changes.push(
                insert_event(
                    sql,
                    tenant,
                    company_id,
                    &updated,
                    Some(current.status),
                    actor,
                    reason.as_deref(),
                )
                .await?,
            );
            Ok(((), changes))
        })
    })
    .await?;
    saved(tx, scope, company_id, request_id).await
}

pub(crate) async fn prepare_submit(
    client: bilibi_ports::PortClient<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    lock: bool,
) -> Result<std::result::Result<Request, Refusal>> {
    let request = match bilibi_ports::on_client!(client, |c| load_request(
        c, scope, company_id, request_id, lock
    )
    .await)?
    {
        Ok(request) => request,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if let Err(refusal) = require_status(&request, &[RequestStatus::Draft], "submitted") {
        return Ok(Err(refusal));
    }
    if request.lines.is_empty() {
        return Ok(Err(Refusal::NoLines));
    }
    if let Err(refusal) = crate::request_guard::check(client, scope, company_id, &request).await? {
        return Ok(Err(refusal));
    }
    Ok(Ok(request))
}

pub(crate) async fn submit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
) -> Result<Outcome<Request>> {
    let mut request = match prepare_submit(
        bilibi_ports::PortClient::from(tx.sql()),
        scope,
        company_id,
        request_id,
        true,
    )
    .await?
    {
        Ok(request) => request,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let engine = crate::request_approval::engine()?;
    let has_policy = match engine
        .approval_submission_policy_on(tx.sql(), scope, crate::request_approval::CASE, company_id)
        .await
    {
        Ok(_) => true,
        Err(Error::NotFound) => false,
        Err(err) => return Err(err),
    };
    if has_policy {
        let resolved = crate::request_approval::resolve_currency(
            tx.sql(),
            scope,
            company_id,
            request.currency_code.as_deref(),
            crate::request_approval::currencies()?,
        )
        .await?;
        let Some(currency) = resolved else {
            return Ok(Outcome::Refused(Refusal::Invalid(vec![FieldError::new(
                "currency_code",
                "is required when approval rules are active",
            )])));
        };
        if request.currency_code.is_none() {
            let before = request.clone();
            let req_id = request.id;
            let code = currency.clone();
            let updated = tx
                .mutate(move |sql| {
                    Box::pin(async move {
                        let row = sql
                            .query_one(
                                &format!(
                                    "UPDATE supply_chain_purchasing_requests SET currency_code=$3,updated_at=now() AT TIME ZONE 'UTC' \
                                     WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                                ),
                                &[&company_id, &req_id, &code],
                            )
                            .await?;
                        let after = from_row(&row)?;
                        let change = Change {
                            kind: "supply_chain.purchasing.request".into(),
                            id: after.id,
                            old: to_json(&before),
                            new: to_json(&after),
                        };
                        Ok((after, vec![change]))
                    })
                })
                .await?;
            request.currency_code = updated.currency_code;
        }
    }
    let version = request.version;
    let submitted = transition(
        tx,
        scope,
        company_id,
        request,
        RequestStatus::Submitted,
        None,
    )
    .await?;
    let Outcome::Saved(req) = submitted else {
        return Ok(submitted);
    };
    if has_policy {
        let approval_id = engine
            .submit_approval_in(
                tx,
                scope,
                crate::request_approval::CASE,
                req.id,
                &format!("supply_chain.purchase_request:{}:v{version}", req.id),
                None,
            )
            .await?;
        let before = req.clone();
        let req_id = req.id;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        &format!(
                            "UPDATE supply_chain_purchasing_requests SET approval_request_id=$3 \
                             WHERE company_id=$1 AND id=$2 RETURNING {COLUMNS}"
                        ),
                        &[&company_id, &req_id, &approval_id],
                    )
                    .await?;
                let after = from_row(&row)?;
                let change = Change {
                    kind: "supply_chain.purchasing.request".into(),
                    id: after.id,
                    old: to_json(&before),
                    new: to_json(&after),
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        return saved(tx, scope, company_id, req.id).await;
    }
    Ok(Outcome::Saved(req))
}

/// Applies the terminal outcome of a `base/workflow` approval round inside
/// Workflow's own mutation transaction.
pub(crate) async fn apply_workflow_outcome(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request: Request,
    outcome: ApprovalOutcome,
    reason_text: &str,
) -> Result<()> {
    let (to, note) = match outcome {
        ApprovalOutcome::Approved => (
            RequestStatus::Approved,
            optional_text("reason", reason_text, 500).unwrap_or(None),
        ),
        ApprovalOutcome::Rejected => (
            RequestStatus::Rejected,
            optional_text("reason", reason_text, 500)
                .unwrap_or(None)
                .or_else(|| Some("Rejected in workflow approval.".into())),
        ),
        ApprovalOutcome::Recalled => (
            RequestStatus::Draft,
            optional_text("reason", reason_text, 500)
                .unwrap_or(None)
                .or_else(|| Some("Recalled from approval.".into())),
        ),
    };
    let _ = transition(tx, scope, company_id, request, to, note).await?;
    Ok(())
}

pub(crate) fn check_decide(
    scope: &Scope,
    request: &Request,
    to: RequestStatus,
    reason_text: &str,
) -> std::result::Result<Option<String>, Refusal> {
    require_status(request, &[RequestStatus::Submitted], to.as_str())?;
    if request.approval_request_id.is_some() {
        return Err(Refusal::ManagedByWorkflow);
    }
    if request.submitted_by_user_id == Some(scope.user()) {
        return Err(Refusal::OwnRequest);
    }
    reason(reason_text, to == RequestStatus::Rejected)
        .map_err(|error| Refusal::Invalid(vec![error]))
}

/// Approves or rejects a submitted request: someone other than its
/// submitter decides, and a rejection needs a reason.
pub(crate) async fn decide(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    to: RequestStatus,
    reason_text: &str,
) -> Result<Outcome<Request>> {
    let request = match locked(tx, scope, company_id, request_id).await? {
        Ok(request) => request,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    let reason = match check_decide(scope, &request, to, reason_text) {
        Ok(reason) => reason,
        Err(refusal) => return Ok(Outcome::Refused(refusal)),
    };
    transition(tx, scope, company_id, request, to, reason).await
}

pub(crate) async fn prepare_cancel(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    reason_text: &str,
    lock: bool,
) -> Result<std::result::Result<(Request, Option<String>), Refusal>> {
    let request = match load_request(client, scope, company_id, request_id, lock).await? {
        Ok(request) => request,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let open = [
        RequestStatus::Draft,
        RequestStatus::Submitted,
        RequestStatus::Approved,
    ];
    if let Err(refusal) = require_status(&request, &open, "cancelled") {
        return Ok(Err(refusal));
    }
    if request.status == RequestStatus::Submitted && request.approval_request_id.is_some() {
        return Ok(Err(Refusal::ManagedByWorkflow));
    }
    let reason = match reason(reason_text, true) {
        Ok(reason) => reason,
        Err(error) => return Ok(Err(Refusal::Invalid(vec![error]))),
    };
    Ok(Ok((request, reason)))
}

pub(crate) async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    request_id: i64,
    reason_text: &str,
) -> Result<Outcome<Request>> {
    let (request, reason) =
        match prepare_cancel(tx.sql(), scope, company_id, request_id, reason_text, true).await? {
            Ok(pair) => pair,
            Err(refusal) => return Ok(Outcome::Refused(refusal)),
        };
    transition(
        tx,
        scope,
        company_id,
        request,
        RequestStatus::Cancelled,
        reason,
    )
    .await
}
