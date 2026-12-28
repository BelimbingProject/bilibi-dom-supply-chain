//! Receive goods against one sent purchase order and save a draft receipt
//! (Bilimbi `Receiving.Web.ReceiveLive`). Choosing an order is a read: the
//! page keeps it in its address (`?order=<id>`).
use super::attachments::{uploads, UPLOAD_FILES};
use super::{capabilities, label, render, text, Core, Flash};
use crate::contributions::RECEIPTS_PATH;
use crate::{NewReceipt, NewReceiptLine, MANAGE_RECEIPTS};
use askama::Template;
use bilibi_agent_api::ContractFileRef;
use bilibi_database::{Error, Result};
use bilibi_supply_chain_purchasing::{OrderStatus, ReceiptSource, ReceivableOrder};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, Choice, EmptyState, Field, FilterToolbar, FlashMap, Html, InputKind,
    StatusKind, ToolbarControl, Uploads,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

/// The order statuses goods are received against (Bilimbi
/// `Receiving.receivable_order_statuses/0`).
const RECEIVABLE: [OrderStatus; 2] = [OrderStatus::Sent, OrderStatus::PartiallyReceived];
/// Purchasing's order list, the page this picker points a reader to.
const ORDERS_PATH: &str = "/supply-chain/purchase-orders";
const LINE_FIELDS: [&str; 3] = ["received_quantity", "rejected_quantity", "rejection_reason"];

#[derive(Template)]
#[template(path = "receive.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    back: Html,
    can_manage: bool,
    picker: Html,
    /// What the empty picker says, when it has nothing to choose.
    note: Option<&'static str>,
    actions: Html,
    order: Option<&'a ReceiptSource>,
    received_on: Field,
    supplier_reference: Field,
    notes: Field,
    lines: Vec<LineRow<'a>>,
    files: Html,
    unavailable: Html,
    forbidden: Html,
}
struct LineRow<'a> {
    id: i64,
    number: i32,
    description: &'a str,
    reference: Option<&'a str>,
    ordered: String,
    received: String,
    outstanding: String,
    inputs: [Field; 3],
}

pub(super) struct Receive {
    core: Arc<Core>,
    order_id: Option<i64>,
    order: Option<ReceiptSource>,
    orders: Vec<ReceivableOrder>,
    has_matches: bool,
    /// No company where the reader may receive against orders.
    no_companies: bool,
    /// The order read was refused or the company was gone.
    read_failed: bool,
    /// The active company when the reader may both receive and view purchase
    /// orders there: the only company the order list may be linked to.
    listable_company: Option<i64>,
    order_search: String,
    can_manage: bool,
    form: HashMap<String, String>,
    /// Today where the order's company is, the receipt date the form starts on.
    today: String,
    rows: HashMap<i64, HashMap<String, String>>,
    uploads: Uploads,
    flash: Flash,
    redirect: Option<(String, String)>,
}
impl Receive {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Self {
        Self {
            core,
            order_id: chosen(query),
            order: None,
            orders: vec![],
            has_matches: false,
            no_companies: false,
            read_failed: false,
            listable_company: None,
            order_search: String::new(),
            can_manage: false,
            form: HashMap::new(),
            today: String::new(),
            rows: HashMap::new(),
            uploads: uploads(),
            flash: Flash::default(),
            redirect: None,
        }
    }
    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.can_manage = capabilities(db, scope).await?.contains(MANAGE_RECEIPTS);
        let p = &self.core.purchasing;
        let companies = super::allowed_companies(p, db, scope, crate::contributions::VIEW).await?;
        let ids: Vec<i64> = companies.iter().map(|company| company.id).collect();
        let order_companies = {
            let c = db.get().await?;
            bilibi_authz::companies_reaching(
                &**c,
                scope,
                &ids,
                &[
                    bilibi_supply_chain_purchasing::VIEW,
                    bilibi_supply_chain_purchasing::RECEIVE_ORDERS,
                ],
            )
            .await?
            .into_iter()
            .collect::<Vec<_>>()
        };
        self.no_companies = order_companies.is_empty();
        self.listable_company = match scope
            .current_company()
            .map(|id| id.get())
            .filter(|id| order_companies.contains(id))
        {
            Some(company) => super::purchasing_view_companies(p, db, scope, &[company])
                .await?
                .into_iter()
                .next(),
            None => None,
        };
        self.order = match self.order_id {
            Some(id) => match p.receipt_source(db, scope, id).await {
                Ok(order) => order.filter(|o| {
                    order_companies.contains(&o.company_id)
                        && RECEIVABLE.contains(&o.status)
                        && !o.opening
                }),
                Err(Error::Forbidden | Error::NotFound) => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let company = match &self.order {
            Some(order) => bilibi_party_ids::OrganisationId::new(order.company_id).ok(),
            None => scope.current_company(),
        };
        self.today = {
            let client = db.get().await?;
            bilibi_datetime::company_today(&**client, scope, company)
                .await?
                .to_string()
        };
        // At most 50 matches. The order already open stays a choice even
        // when the search would leave it out.
        self.read_failed = false;
        let mut orders = match p
            .receivable_orders(db, scope, &order_companies, &self.order_search, 50)
            .await
        {
            Ok(list) => list,
            Err(Error::Forbidden | Error::NotFound) => {
                self.read_failed = !order_companies.is_empty();
                Vec::new()
            }
            Err(e) => return Err(e),
        };
        self.has_matches = !orders.is_empty();
        if let Some(order) = &self.order {
            if !orders.iter().any(|choice| choice.id == order.id) {
                orders.insert(
                    0,
                    ReceivableOrder {
                        id: order.id,
                        company_id: order.company_id,
                        order_number: order.order_number,
                        reference: order.reference.clone(),
                        status: order.status,
                        supplier_name: order.supplier_name.clone(),
                    },
                );
            }
        }
        self.orders = orders;
        Ok(())
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "clear-flash" => self.flash.clear(payload.get("key").and_then(Value::as_str)),
            "filters" => {
                let posted = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(value) = posted.get("order_search") {
                    self.order_search = value.clone();
                }
                if let Some(value) = posted.get("order") {
                    let next = params::positive_id(Some(value.as_str()));
                    if next != self.order_id {
                        self.rows.clear();
                        let _ = self.uploads.consume(UPLOAD_FILES);
                    }
                    self.order_id = next;
                }
            }
            "clear_search" => self.order_search.clear(),
            "receipt_form" => self.read_form(payload),
            "save_receipt" => {
                self.can_manage = capabilities(db, scope).await?.contains(MANAGE_RECEIPTS);
                if !self.can_manage {
                    self.flash.forbidden("record goods receipts");
                    return Ok(());
                }
                // The order the page showed, as Bilimbi's assigns hold it
                // from the last address change: if it stopped being
                // receivable since, the facade's refusal says why.
                let Some(order) = self.order.as_ref() else {
                    self.flash.error("Choose a purchase order first.");
                    return Ok(());
                };
                let order_id = order.id;
                let company = order.company_id;
                self.read_form(payload);
                let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
                let input = NewReceipt {
                    order_id,
                    received_on: Some(value("received_on")),
                    supplier_reference: value("supplier_reference"),
                    notes: value("notes"),
                    lines: self.lines(),
                };
                let outcome = {
                    let ready = self.uploads.ready(UPLOAD_FILES);
                    let refs: Vec<ContractFileRef<'_>> =
                        ready.iter().copied().map(Into::into).collect();
                    super::calls::submit_with_files(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "save_receipt",
                        crate::agent::CREATE,
                        super::calls::receipt(company, &input),
                        &refs,
                    )
                    .await?
                };
                match outcome {
                    Ok(saved) => {
                        let _ = self.uploads.consume(UPLOAD_FILES);
                        self.redirect = Some((
                            super::address(saved.number("id")?),
                            format!(
                                "Goods receipt {} saved as a draft.",
                                saved.number("receipt_number")?
                            ),
                        ))
                    }
                    Err(message) => self.flash.error(message),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
    /// The header fields and the per-order-line rows the form posted
    /// (`receipt[...]`, `receipt[lines][<order_line_id>][...]`).
    fn read_form(&mut self, payload: &Value) {
        self.form.clear();
        self.rows.clear();
        let entries = payload
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k, v.as_str()?)));
        for (key, value) in entries {
            let Some(inner) = key
                .strip_prefix("receipt[")
                .and_then(|k| k.strip_suffix(']'))
            else {
                continue;
            };
            if let Some(rest) = inner.strip_prefix("lines][") {
                if let Some((id, field)) = rest.split_once("][") {
                    if let (Some(id), true) =
                        (params::positive_id(Some(id)), LINE_FIELDS.contains(&field))
                    {
                        self.rows
                            .entry(id)
                            .or_default()
                            .insert(field.into(), value.into());
                    }
                }
            } else if ["received_on", "supplier_reference", "notes"].contains(&inner) {
                self.form.insert(inner.into(), value.into());
            }
        }
    }
    /// One line per posted row with an accepted or rejected quantity, in
    /// order-line order (Bilimbi `Forms.lines_from_params/1`).
    fn lines(&self) -> Vec<NewReceiptLine> {
        let rows: BTreeMap<_, _> = self.rows.iter().collect();
        rows.into_iter()
            .filter_map(|(id, row)| {
                let v = |field: &str| row.get(field).cloned().unwrap_or_default();
                let (received, rejected) = (v("received_quantity"), v("rejected_quantity"));
                (!received.trim().is_empty() || !rejected.trim().is_empty()).then(|| {
                    NewReceiptLine {
                        order_line_id: *id,
                        received_quantity: received,
                        rejected_quantity: rejected,
                        rejection_reason: v("rejection_reason"),
                        unit_weight: v("unit_weight"),
                    }
                })
            })
            .collect()
    }
    /// What an empty picker says and offers: one distinct answer for no
    /// company, a failed read, no order and a search that found none, and
    /// never a destination the reader may not open.
    fn way_out(&self) -> Result<(Option<&'static str>, Html)> {
        let searching = !self.order_search.trim().is_empty();
        let list = self.orders_href();
        let (note, clear) = if self.no_companies {
            (
                "No company is open to you for receiving goods. Ask an administrator for access.",
                false,
            )
        } else if self.read_failed {
            ("The purchase orders could not be read. Try again.", false)
        } else if self.has_matches {
            return Ok((None, Html::EMPTY));
        } else if searching {
            (
                "No sent or partly received order matches this search.",
                true,
            )
        } else if list.is_some() {
            (
                "Choose a sent or partly received order. Opening orders are for history.",
                false,
            )
        } else {
            (
                "Choose a sent or partly received order. Opening orders are for history. Ask Purchasing to check that the order was sent or released.",
                false,
            )
        };
        let mut actions = Html::EMPTY;
        if clear {
            actions.push(&render(&Button {
                id: "order-picker-clear",
                event: "clear_search",
                button_type: "button",
                body: Html::text("Clear search"),
                ..Button::default()
            })?);
        }
        if let (Some(href), false) = (list, self.no_companies || self.read_failed) {
            actions.push(&render(&Button {
                id: "order-picker-orders",
                href: &href,
                body: Html::text("View purchase orders"),
                ..Button::default()
            })?);
        }
        Ok((Some(note), actions))
    }
    /// The purchase order list for the active company, only when the reader
    /// holds Purchasing view there. The list takes one status at a time, so it
    /// stays unfiltered.
    fn orders_href(&self) -> Option<String> {
        self.listable_company
            .map(|company| format!("{ORDERS_PATH}?company={company}"))
    }
    pub(super) fn render(&self) -> Result<String> {
        let value = |key: &str| self.form.get(key).cloned();
        let field = |name: &str, title: &str| {
            Field::in_form("receipt", name)
                .label(title)
                .value(value(name).unwrap_or_default())
        };
        let picked = self
            .orders
            .iter()
            .find(|order| Some(order.id) == self.order_id)
            .map(|order| Choice::new(order_label(order), order.id.to_string()))
            .unwrap_or_else(|| Choice::new("Choose a sent order", ""));
        let picker = render(&FilterToolbar::new(
            "order-filters",
            vec![ToolbarControl::combobox(
                "order-picker-order",
                "order",
                "Order",
                &picked,
                "",
                &self.order_search,
                self.orders
                    .iter()
                    .map(|order| Choice::new(order_label(order), order.id.to_string()))
                    .collect(),
            )],
        ))?;
        let (note, actions) = self.way_out()?;
        let lines = self.order.as_ref().map_or(vec![], |order| {
            order
                .lines
                .iter()
                .map(|line| {
                    let row = self.rows.get(&line.id);
                    LineRow {
                        id: line.id,
                        number: line.line_number,
                        description: &line.description,
                        reference: line.external_item_ref.as_deref(),
                        ordered: format!("{} {}", super::format_qty(line.quantity), line.unit),
                        received: super::format_qty(line.received_quantity),
                        outstanding: super::format_qty(line.quantity - line.received_quantity),
                        inputs: LINE_FIELDS.map(|name| {
                            let control =
                                Field::named(format!("receipt[lines][{}][{name}]", line.id))
                                    .id(format!("receipt_lines_{}_{name}", line.id))
                                    .aria_label(format!(
                                        "Line {} {}",
                                        line.line_number,
                                        match name {
                                            "received_quantity" => "accepted quantity",
                                            "rejected_quantity" => "rejected quantity",
                                            _ => "rejection reason",
                                        }
                                    ))
                                    .value(
                                        row.and_then(|r| r.get(name)).cloned().unwrap_or_default(),
                                    );
                            if name == "rejection_reason" {
                                control.attr("maxlength", "500").wrapper_class("w-full")
                            } else {
                                control.attr("inputmode", "decimal").wrapper_class("w-24")
                            }
                        }),
                    }
                })
                .collect()
        });
        View {
            flash: self.flash.map(),
            back: render(&BackLink {
                href: RECEIPTS_PATH,
                title: "Back to goods receipts",
                ..BackLink::default()
            })?,
            can_manage: self.can_manage,
            picker,
            note,
            actions,
            order: self.order.as_ref(),
            received_on: field("received_on", "Received on")
                .required()
                .kind(InputKind::Date)
                .value(value("received_on").unwrap_or_else(|| self.today.clone())),
            supplier_reference: field("supplier_reference", "Delivery note"),
            notes: field("notes", "Notes").kind(InputKind::Textarea),
            lines,
            files: render(
                &self
                    .uploads
                    .input(UPLOAD_FILES, "receipt-files")
                    .label("Photos or files")
                    .wrapper_class("mt-4 mb-4"),
            )?,
            unavailable: if self.order_id.is_some() && self.order.is_none() {
                render(
                    &EmptyState::missing(
                        "This purchase order cannot be received against.",
                        "It is not sent or partially received, belongs to another company, or the link is out of date.",
                    )
                    .id("order-unavailable"),
                )?
            } else {
                Html::EMPTY
            },
            forbidden: render(
                &EmptyState::forbidden("record goods receipts").id("receive-forbidden"),
            )?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Receive {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(q) => {
                    let next = chosen(q);
                    if next != self.order_id {
                        self.rows.clear();
                        let _ = self.uploads.consume(UPLOAD_FILES);
                    }
                    self.order_id = next;
                }
                LiveInput::Event(p) => {
                    self.event(request.db, request.scope, request.credential, p)
                        .await?
                }
            }
            self.load(request.db, request.scope).await?;
            let (redirect, flash) = self
                .redirect
                .take()
                .map_or((None, None), |(path, message)| {
                    (Some(path), Some((StatusKind::Success, message)))
                });
            Ok(LiveBody {
                html: self.render()?,
                query: self
                    .order_id
                    .map(|id| HashMap::from([("order".into(), id.to_string())]))
                    .unwrap_or_default(),
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }

    fn uploads(&mut self) -> Option<&mut Uploads> {
        Some(&mut self.uploads)
    }
}

fn chosen(query: &HashMap<String, String>) -> Option<i64> {
    params::positive_id(query.get("order").map(String::as_str))
}
fn order_label(order: &ReceivableOrder) -> String {
    let supplier = if order.supplier_name.is_empty() {
        "supplier"
    } else {
        order.supplier_name.as_str()
    };
    let status = label(order.status.as_str());
    match order
        .reference
        .as_deref()
        .filter(|reference| !reference.is_empty())
    {
        Some(reference) => format!(
            "PO #{} · {reference} · {supplier} · {status}",
            order.order_number
        ),
        None => format!("PO #{} · {supplier} · {status}", order.order_number),
    }
}
