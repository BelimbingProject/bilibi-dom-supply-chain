//! `/supply-chain/delivery-notices`: the company's forwarders, delivery
//! notices and freight bills. A notice or bill is decided here by staff;
//! the supplier and forwarder that own them write from the portal.
//!
//! Every write-shaped event checks its capability again, and the facade's
//! operation checks it once more inside the write. A refusal is a flash.
use super::delivery_detail::{dialog, selected_card, PendingRejection, Rejection};
use super::lists::{browse_of, columns, paged_table, realign, table, with_pages};
use super::{can, company_id, render, text, Core, Flash};
use crate::vendor_rights::Adding;
use crate::{
    DeliveryNotice, FieldError, Forwarder, Outcome, Refusal, APPROVE_ORDERS, CONFIGURE,
    MANAGE_ORDERS,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    Button, ColumnsOutcome, EmptyState, Field, FilterToolbar, FlashMap, FlexRow, Html, InputKind,
    ListColumns, ListSpec, ListState, SortDir, Toggle, ToolbarControl,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

static NOTICE_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    with_pages(ListSpec {
        sortable: [
            "number",
            "order",
            "supplier",
            "status",
            "forwarder",
            "expected",
        ]
        .into_iter()
        .map(|column| {
            (
                column.to_owned(),
                if column == "number" || column == "order" || column == "expected" {
                    SortDir::Desc
                } else {
                    SortDir::Asc
                },
            )
        })
        .collect(),
        default_sort: Some("number".into()),
        omit_defaults: true,
        ..ListSpec::default()
    })
    .shared()
    .expect("delivery notice list spec")
});

const FORWARDER_FIELDS: [&str; 5] = ["code", "name", "contact_name", "email", "phone"];

#[derive(Template)]
#[template(path = "deliveries.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    can_configure: bool,
    forwarder_open: bool,
    forwarder_fields: Vec<Field>,
    forwarders: Html,
    notice_toolbar: Html,
    notices: Html,
    selected: Html,
    dialog: Html,
}

pub(super) struct Deliveries {
    core: Arc<Core>,
    forwarders: Vec<Forwarder>,
    notices: Vec<DeliveryNotice>,
    notice_total: i64,
    selected: Option<DeliveryNotice>,
    forwarder_form: HashMap<String, String>,
    forwarder_errors: BTreeMap<String, Vec<String>>,
    forwarder_open: bool,
    can_configure: bool,
    can_approve: bool,
    can_manage: bool,
    assign_error: Option<String>,
    rows_changed: bool,
    forwarder_columns: ListColumns,
    notice_columns: ListColumns,
    notice_list: ListState,
    pending: Option<PendingRejection>,
    flash: Flash,
}

impl Deliveries {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        let forwarder_columns = ListColumns::mount(
            "forwarders-table",
            columns(
                &[
                    ("code", "Code"),
                    ("name", "Name"),
                    ("contact", "Contact"),
                    ("state", "State"),
                ],
                &[],
            ),
        )
        .map_err(|_| Error::Internal)?;
        let notice_defs = columns(
            &[
                ("number", "Notice"),
                ("order", "Order"),
                ("supplier", "Supplier"),
                ("status", "Status"),
                ("forwarder", "Forwarder"),
                ("expected", "Expected"),
            ],
            &["number"],
        );
        let notice_columns = ListColumns::mount("delivery-notices-table", notice_defs)
            .map_err(|_| Error::Internal)?;
        Ok(Self {
            core,
            forwarders: Vec::new(),
            notices: Vec::new(),
            notice_total: 0,
            selected: None,
            forwarder_form: HashMap::new(),
            forwarder_errors: BTreeMap::new(),
            forwarder_open: false,
            can_configure: false,
            can_approve: false,
            can_manage: false,
            assign_error: None,
            rows_changed: true,
            forwarder_columns,
            notice_columns,
            notice_list: ListState::parse(query, NOTICE_SPEC.clone())
                .map_err(|_| Error::Internal)?,
            pending: None,
            flash: Flash::default(),
        })
    }

    pub(super) async fn load(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let grants = super::capabilities(db, &self.core, scope).await?;
        self.can_configure = grants.contains(CONFIGURE);
        self.can_approve = grants.contains(APPROVE_ORDERS);
        self.can_manage = grants.contains(MANAGE_ORDERS);
        self.forwarder_open &= self.can_configure && Adding::Forwarder.allowed(&grants);
        if !self.rows_changed {
            return Ok(());
        }
        let company = company_id(scope)?;
        let purchasing = &self.core.purchasing;
        self.forwarders = match purchasing.list_forwarders(db, scope, company, false).await {
            Ok(rows) => rows,
            Err(Error::Forbidden | Error::NotFound) => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut page = match purchasing
            .browse_delivery_notices(db, scope, company, &browse_of(&self.notice_list))
            .await
        {
            Ok(page) => page,
            Err(Error::Forbidden | Error::NotFound) => crate::ListPage {
                rows: vec![],
                total: 0,
            },
            Err(error) => return Err(error),
        };
        if realign(&mut self.notice_list, page.total) {
            page = match purchasing
                .browse_delivery_notices(db, scope, company, &browse_of(&self.notice_list))
                .await
            {
                Ok(page) => page,
                Err(Error::Forbidden | Error::NotFound) => crate::ListPage {
                    rows: vec![],
                    total: 0,
                },
                Err(error) => return Err(error),
            };
        }
        self.notice_total = page.total;
        self.notices = page.rows;
        let kept = self.selected.clone();
        self.selected = match kept.as_ref().map(|notice| notice.id) {
            Some(id) => match self.notices.iter().find(|notice| notice.id == id).cloned() {
                Some(notice) => Some(notice),
                None => match purchasing.get_delivery_notice(db, scope, company, id).await {
                    Ok(notice) => notice,
                    Err(Error::Forbidden | Error::NotFound) => None,
                    Err(error) => return Err(error),
                },
            },
            None => None,
        };
        self.forwarder_columns
            .load(&self.forwarders, |forwarder| forwarder.id.to_string());
        self.notice_columns
            .load(&self.notices, |notice| notice.id.to_string());
        Ok(())
    }

    fn query(&self) -> HashMap<String, String> {
        self.notice_list.to_params()
    }

    async fn event(&mut self, db: &mut Db, scope: &Scope, payload: &Value) -> Result<()> {
        match text(payload, "type") {
            "forwarders_grid" => {
                if let ColumnsOutcome::Sort(column) = self.forwarder_columns.handle(
                    &bilibi_ui::params::string_values_checked(
                        payload,
                        bilibi_ui::params::FIELD_LIMIT,
                    )
                    .map_err(Error::refused)?,
                ) {
                    let _ = column;
                }
            }
            "notices_grid" => {
                if let ColumnsOutcome::Sort(column) = self.notice_columns.handle(
                    &bilibi_ui::params::string_values_checked(
                        payload,
                        bilibi_ui::params::FIELD_LIMIT,
                    )
                    .map_err(Error::refused)?,
                ) {
                    if !self.notice_list.next_sort(&column) {
                        return Err(Error::Invalid);
                    }
                }
            }
            "filters" => {
                let posted = bilibi_ui::params::form_values_checked(
                    payload,
                    "filters",
                    bilibi_ui::params::FIELD_LIMIT,
                )
                .map_err(Error::refused)?;
                self.notice_list.apply_filters(&posted);
            }
            "page" => {
                self.notice_list
                    .put_page(payload.get("page").and_then(Value::as_str));
            }
            "clear-flash" => {
                self.flash.clear(payload.get("key").and_then(Value::as_str));
                self.rows_changed = false;
            }
            "open_forwarder" | "close_forwarder" => {
                let granted = super::capabilities(db, &self.core, scope).await?;
                self.can_configure = granted.contains(CONFIGURE);
                self.rows_changed = false;
                let opening = text(payload, "type") == "open_forwarder";
                if !self.can_configure {
                    self.forwarder_open = false;
                    self.flash.forbidden("change delivery notices");
                } else if opening && !Adding::Forwarder.allowed(&granted) {
                    // Core guards the company a forwarder adds; the refusal
                    // names the role that holds that right.
                    self.forwarder_open = false;
                    self.flash.error(Adding::Forwarder.sentence());
                } else {
                    self.forwarder_open = opening;
                }
            }
            "open_notice" => {
                self.rows_changed = false;
                self.assign_error = None;
                let id: Option<i64> = text(payload, "id").parse().ok();
                self.selected = id.and_then(|id| self.notices.iter().find(|n| n.id == id).cloned());
            }
            "save_forwarder" | "toggle_forwarder" => {
                self.can_configure = can(db, &self.core, scope, CONFIGURE).await?;
                if self.can_configure {
                    self.write_forwarder(db, scope, payload).await?;
                } else {
                    self.flash.forbidden("change delivery notices");
                }
            }
            "assign_forwarder" | "accept_notice" | "accept_bill" => {
                let capability = if text(payload, "type") == "assign_forwarder" {
                    MANAGE_ORDERS
                } else {
                    APPROVE_ORDERS
                };
                if !can(db, &self.core, scope, capability).await? {
                    self.flash.forbidden("change delivery notices");
                    return Ok(());
                }
                self.write_notice(db, scope, payload).await?;
            }
            "reject_notice" | "reject_bill" => {
                if !can(db, &self.core, scope, APPROVE_ORDERS).await? {
                    self.flash.forbidden("change delivery notices");
                    return Ok(());
                }
                let reason = text(payload, "reason").trim().to_owned();
                if reason.is_empty() {
                    self.flash.error("Enter a reason before rejecting.");
                    return Ok(());
                }
                let target = if text(payload, "type") == "reject_notice" {
                    text(payload, "notice_id")
                        .parse()
                        .ok()
                        .map(Rejection::Notice)
                } else {
                    text(payload, "bill_id").parse().ok().map(Rejection::Bill)
                };
                let Some(target) = target else {
                    self.flash
                        .error("That delivery record is no longer available.");
                    return Ok(());
                };
                self.pending = Some(PendingRejection { target, reason });
            }
            "confirm_decision" => {
                if let Some(pending) = self.pending.take() {
                    self.reject(db, scope, pending).await?;
                }
            }
            "dismiss_decision" => self.pending = None,
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    async fn write_forwarder(&mut self, db: &mut Db, scope: &Scope, payload: &Value) -> Result<()> {
        let company = company_id(scope)?;
        match text(payload, "type") {
            "save_forwarder" => {
                let form = form_values(payload, "forwarder", &FORWARDER_FIELDS);
                let input = crate::NewForwarder {
                    code: form.get("code").cloned().unwrap_or_default(),
                    name: form.get("name").cloned().unwrap_or_default(),
                    contact_name: form.get("contact_name").cloned().unwrap_or_default(),
                    email: form.get("email").cloned().unwrap_or_default(),
                    phone: form.get("phone").cloned().unwrap_or_default(),
                    active: true,
                };
                match self
                    .core
                    .purchasing
                    .create_forwarder(db, scope, company, &input)
                    .await?
                {
                    Outcome::Saved(saved) => {
                        self.forwarder_form.clear();
                        self.forwarder_errors.clear();
                        self.forwarder_open = false;
                        self.rows_changed = true;
                        self.flash
                            .success(format!("Forwarder {} added.", saved.code));
                    }
                    Outcome::Refused(Refusal::Invalid(errors)) => {
                        self.forwarder_form = form;
                        self.forwarder_errors = field_errors(&errors);
                        self.forwarder_open = true;
                    }
                    Outcome::Refused(refusal) => self.flash.error(refusal.text()),
                    Outcome::CompanyArchived => {
                        self.flash.error("This company is archived and read-only.")
                    }
                }
            }
            "toggle_forwarder" => {
                let Some((shown, active)) = super::switch_press(payload, "id").and_then(|press| {
                    let shown = self.forwarders.iter().find(|row| row.id == press.0)?;
                    Some((shown, press.1))
                }) else {
                    self.flash.error("That forwarder is no longer available.");
                    return Ok(());
                };
                let changes = crate::ForwarderChanges {
                    active: Some(active),
                    expected_active: Some(!active),
                    ..crate::ForwarderChanges::default()
                };
                match self
                    .core
                    .purchasing
                    .update_forwarder(db, scope, company, shown.id, &changes)
                    .await?
                {
                    Outcome::Saved(saved) => {
                        self.rows_changed = true;
                        self.flash.success(format!(
                            "Forwarder {} is now {}.",
                            saved.code,
                            if saved.active { "active" } else { "inactive" }
                        ));
                    }
                    Outcome::Refused(refusal) => self.flash.error(refusal.text()),
                    Outcome::CompanyArchived => {
                        self.flash.error("This company is archived and read-only.")
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    async fn write_notice(&mut self, db: &mut Db, scope: &Scope, payload: &Value) -> Result<()> {
        let company = company_id(scope)?;
        let outcome = match text(payload, "type") {
            "assign_forwarder" => {
                self.assign_error = None;
                let Some(notice_id) = text(payload, "notice_id").parse::<i64>().ok() else {
                    self.flash
                        .error("That delivery notice is no longer available.");
                    return Ok(());
                };
                let Some(forwarder_id) = text(payload, "forwarder_id").parse::<i64>().ok() else {
                    self.assign_error = Some("Choose a forwarder.".into());
                    self.flash.error("Choose a forwarder first.");
                    return Ok(());
                };
                self.core
                    .purchasing
                    .assign_forwarder(db, scope, company, notice_id, forwarder_id)
                    .await?
            }
            "accept_notice" => {
                let Some(notice_id) = text(payload, "notice_id").parse::<i64>().ok() else {
                    self.flash
                        .error("That delivery notice is no longer available.");
                    return Ok(());
                };
                self.core
                    .purchasing
                    .decide_delivery_notice(db, scope, company, notice_id, true, None)
                    .await?
            }
            "accept_bill" => {
                let Some(bill_id) = text(payload, "bill_id").parse::<i64>().ok() else {
                    self.flash
                        .error("That freight bill is no longer available.");
                    return Ok(());
                };
                let outcome = self
                    .core
                    .purchasing
                    .decide_freight_bill(db, scope, company, bill_id, true, None)
                    .await?;
                self.report(outcome, "Freight bill accepted.");
                return Ok(());
            }
            _ => return Err(Error::Invalid),
        };
        let saved = match text(payload, "type") {
            "assign_forwarder" => "Forwarder assigned.",
            "accept_notice" => "Delivery notice accepted.",
            _ => "Saved.",
        };
        self.report(outcome, saved);
        Ok(())
    }

    fn report<T>(&mut self, outcome: Outcome<T>, saved: &str) {
        match outcome {
            Outcome::Saved(_) => {
                self.rows_changed = true;
                self.flash.success(saved);
            }
            Outcome::Refused(refusal) => self.flash.error(refusal.text()),
            Outcome::CompanyArchived => self.flash.error("This company is archived and read-only."),
        }
    }

    async fn reject(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        pending: PendingRejection,
    ) -> Result<()> {
        let company = company_id(scope)?;
        match pending.target {
            Rejection::Notice(id) => {
                let outcome = self
                    .core
                    .purchasing
                    .decide_delivery_notice(db, scope, company, id, false, Some(&pending.reason))
                    .await?;
                self.report(outcome, "Delivery notice rejected.");
            }
            Rejection::Bill(id) => {
                let outcome = self
                    .core
                    .purchasing
                    .decide_freight_bill(db, scope, company, id, false, Some(&pending.reason))
                    .await?;
                self.report(outcome, "Freight bill rejected.");
            }
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let forwarder_fields = FORWARDER_FIELDS
            .iter()
            .map(|key| {
                let mut field = Field::in_form("forwarder", key)
                    .value(self.forwarder_form.get(*key).cloned().unwrap_or_default());
                if let Some(messages) = self.forwarder_errors.get(*key) {
                    field = field.errors(messages.clone());
                }
                match *key {
                    "code" => field.label("Code").required().hint("Fixed once saved."),
                    "name" => field.label("Name").required(),
                    "contact_name" => field.label("Contact name"),
                    "email" => field.label("Email").kind(InputKind::Email),
                    "phone" => field.label("Phone"),
                    _ => field,
                }
            })
            .collect();
        View {
            flash: self.flash.map(),
            can_configure: self.can_configure,
            forwarder_open: self.forwarder_open,
            forwarder_fields,
            forwarders: self.forwarders_table()?,
            notice_toolbar: self.notice_toolbar()?,
            notices: self.notices_table()?,
            selected: selected_card(
                self.selected.as_ref(),
                &self.forwarders,
                self.can_approve,
                self.can_manage,
                self.assign_error.as_deref(),
            )?,
            dialog: dialog(self.pending.as_ref())?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn forwarders_table(&self) -> Result<Html> {
        let rows = self
            .forwarders
            .iter()
            .map(|forwarder| {
                let mut row = FlexRow::new(forwarder.id.to_string())
                    .slot("code", Html::text(&forwarder.code))
                    .slot("name", Html::text(&forwarder.name))
                    .slot(
                        "contact",
                        Html::text(forwarder.contact_name.as_deref().unwrap_or("")),
                    )
                    .slot("state", bilibi_ui::active_badge(forwarder.active));
                if self.can_configure {
                    let toggle_label = format!("{} active", forwarder.name);
                    row.actions = render(&Toggle {
                        on: forwarder.active,
                        label: &toggle_label,
                        id: &format!("forwarder-toggle-{}", forwarder.id),
                        event: "toggle_forwarder",
                        name: "id",
                        value: &super::switch_value(forwarder.id, forwarder.active),
                        disabled: false,
                    })?;
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        table(
            "forwarders-table",
            "Forwarders",
            "forwarders_grid",
            &self.forwarder_columns,
            &ListState::parse(
                &HashMap::new(),
                ListSpec::default().shared().map_err(|_| Error::Internal)?,
            )
            .map_err(|_| Error::Internal)?,
            rows,
            true,
            EmptyState::missing("No forwarders yet.", "Add one above to ship through it."),
        )
    }

    fn notices_table(&self) -> Result<Html> {
        let display = bilibi_datetime::DisplayContext::anonymous();
        let rows = self
            .notices
            .iter()
            .map(|notice| {
                let mut row = FlexRow::new(notice.id.to_string())
                    .slot("number", Html::text(&format!("#{}", notice.notice_number)))
                    .slot("order", Html::text(&format!("PO #{}", notice.order_number)))
                    .slot("supplier", Html::text(&notice.supplier_code))
                    .slot("status", super::portal::delivery_badge(notice.status)?)
                    .slot(
                        "forwarder",
                        Html::text(
                            notice
                                .forwarder_name
                                .as_deref()
                                .or(notice.forwarder_code.as_deref())
                                .unwrap_or(""),
                        ),
                    )
                    .cell(
                        "expected",
                        super::date_cell(&display, notice.expected_on.as_deref()),
                    );
                row.actions = render(&Button {
                    id: &format!("notice-open-{}", notice.id),
                    button_type: "button",
                    event: "open_notice",
                    name: "id",
                    value: &notice.id.to_string(),
                    body: Html::text("Open"),
                    ..Button::default()
                })?;
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let searching = !self.notice_list.search.trim().is_empty();
        paged_table(
            "delivery-notices-table",
            "Delivery notices",
            "notices_grid",
            &self.notice_columns,
            &self.notice_list,
            rows,
            true,
            &["number", "status", "order", "supplier"],
            self.notice_total,
            EmptyState::missing(
                if searching {
                    "No delivery notices match this search."
                } else {
                    "No delivery notices yet."
                },
                if searching {
                    "Try a notice number, an order number, a supplier or a forwarder."
                } else {
                    "Suppliers create them on the portal."
                },
            ),
        )
    }

    fn notice_toolbar(&self) -> Result<Html> {
        let form = self.notice_list.filters_form();
        render(&FilterToolbar::new(
            "notice-filters",
            vec![ToolbarControl::search(
                "notice-search",
                "search",
                "Search delivery notices",
                form.get("search").map_or("", String::as_str),
                "Notice, order, supplier or forwarder",
            )],
        ))
    }
}

impl LiveState<Scope, Error> for Deliveries {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.notice_list = ListState::parse(values, NOTICE_SPEC.clone())
                        .map_err(|_| Error::Internal)?;
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, payload).await?;
                }
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self.query(),
                rows: self.notices.len() + self.forwarders.len(),
                ..LiveBody::default()
            })
        })
    }
}

fn field_errors(errors: &[FieldError]) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for error in errors {
        map.entry(error.field.to_owned())
            .or_default()
            .push(crate::validate::field_message(
                error.field,
                error.line,
                &error.message,
            ));
    }
    map
}

fn form_values(payload: &Value, namespace: &str, fields: &[&str]) -> HashMap<String, String> {
    fields
        .iter()
        .filter_map(|field| {
            let value = payload.get(format!("{namespace}[{field}]"))?.as_str()?;
            Some(((*field).to_owned(), value.to_owned()))
        })
        .collect()
}
