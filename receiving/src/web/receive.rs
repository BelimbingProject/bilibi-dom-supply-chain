//! Receive goods against one sent purchase order and save a draft receipt
//! (Bilimbi `Receiving.Web.ReceiveLive`). Choosing an order is a read: the
//! page keeps it in its address (`?order=<id>`). A delivery notice's Receive
//! button adds `&notice=<id>`: the form then starts with what that notice
//! still has to come and the receipt names the notice.
use super::attachments::{uploads, UPLOAD_FILES};
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::receipt_draft::ReceiptDraft;
use super::{capabilities, label, render, text, CompanyName, Core, Flash};
use crate::contributions::{RECEIPTS_PATH, RECEIVE_PATH};
use crate::MANAGE_RECEIPTS;
use askama::Template;
use bilibi_agent_api::ContractFileRef;
use bilibi_database::{Error, Result};
use bilibi_supply_chain_purchasing::{
    NoticeForReceipt, OrderStatus, ReceiptSource, ReceivableOrder,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Badge, BadgeKind, Button, EmptyState, FilterToolbar, FlashMap, FlexRow, Html,
    ListColumns, ListSpec, ListState, RecordLink, SortDir, StatusKind, ToolbarControl, Uploads,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

/// The order statuses goods are received against (Bilimbi
/// `Receiving.receivable_order_statuses/0`).
const RECEIVABLE: [OrderStatus; 2] = [OrderStatus::Sent, OrderStatus::PartiallyReceived];
/// Purchasing's order list, the page this picker points a reader to.
const ORDERS_PATH: &str = "/supply-chain/purchase-orders";
const TABLE: &str = "receivable-orders";
const FIELDS: &[(&str, &str)] = &[
    ("number", "Order"),
    ("reference", "Reference"),
    ("supplier", "Supplier"),
    ("company", "Buying company"),
    ("status", "Status"),
];

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    let mut spec = with_pages(ListSpec {
        default_sort: Some("newest".into()),
        omit_defaults: true,
        ..ListSpec::default()
    });
    spec.sortable.insert("newest".into(), SortDir::Desc);
    for &(key, _) in FIELDS {
        spec.sortable.insert(
            key.into(),
            if key == "number" {
                SortDir::Desc
            } else {
                SortDir::Asc
            },
        );
    }
    spec.shared().expect("receivable orders list spec")
});

#[derive(Template)]
#[template(path = "receive.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    back: Html,
    can_manage: bool,
    search: Html,
    orders: Html,
    order: Option<&'a ReceiptSource>,
    company: &'a str,
    notice: Html,
    editor: Html,
    unavailable: Html,
    forbidden: Html,
}
pub(super) struct Receive {
    core: Arc<Core>,
    order_id: Option<i64>,
    order: Option<ReceiptSource>,
    /// The delivery notice the address names, while it is one of the chosen
    /// order's and still awaits goods.
    notice_id: Option<i64>,
    notice: Option<NoticeForReceipt>,
    orders: Vec<ReceivableOrder>,
    companies: Vec<CompanyName>,
    list: ListState,
    columns: ListColumns,
    total: i64,
    /// No company where the reader may receive against orders.
    no_companies: bool,
    /// The order read was refused or the company was gone.
    read_failed: bool,
    /// The active company when the reader may both receive and view purchase
    /// orders there: the only company the order list may be linked to.
    listable_company: Option<i64>,
    can_manage: bool,
    draft: ReceiptDraft,
    /// Today where the order's company is, the receipt date the form starts on.
    today: String,
    uploads: Uploads,
    flash: Flash,
    redirect: Option<(String, String)>,
}
impl Receive {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        // no table: reads Purchasing's receivable summary, not full order rows
        let mut columns =
            ListColumns::mount(TABLE, columns(FIELDS, &[])).map_err(|_| Error::Internal)?;
        columns.from_params(query);
        Ok(Self {
            core,
            order_id: chosen(query),
            order: None,
            notice_id: chosen_notice(query),
            notice: None,
            orders: vec![],
            companies: vec![],
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            columns,
            total: 0,
            no_companies: false,
            read_failed: false,
            listable_company: None,
            can_manage: false,
            draft: ReceiptDraft::default(),
            today: String::new(),
            uploads: uploads(),
            flash: Flash::default(),
            redirect: None,
        })
    }
    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.can_manage = capabilities(db, scope).await?.contains(MANAGE_RECEIPTS);
        self.orders.clear();
        self.total = 0;
        if !self.can_manage {
            self.order = None;
            return Ok(());
        }
        let p = &self.core.purchasing;
        self.companies = super::allowed_companies(p, db, scope, crate::contributions::VIEW).await?;
        let ids: Vec<i64> = self.companies.iter().map(|company| company.id).collect();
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
        let previous = self.order.as_ref().map(|o| o.id);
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
        self.notice = match (&self.order, self.notice_id) {
            (Some(order), Some(id)) => match p.notice_for_receipt(db, scope, id).await {
                Ok(notice) => notice
                    .filter(|notice| notice.order_id == order.id && notice.status.awaits_goods()),
                Err(Error::Forbidden | Error::NotFound) => None,
                Err(e) => return Err(e),
            },
            _ => None,
        };
        if let Some(order) = &self.order {
            if previous != Some(order.id) {
                match &self.notice {
                    Some(notice) => self.draft.fill_notice(order, notice),
                    None => self.draft.fill_outstanding(order),
                }
            }
            let client = db.get().await?;
            self.today = bilibi_datetime::company_today(
                &**client,
                scope,
                bilibi_party_ids::OrganisationId::new(order.company_id).ok(),
            )
            .await?
            .to_string();
            return Ok(());
        }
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
        self.read_failed = false;
        // An old link can point past the last page after deliveries are posted.
        for attempt in 0..2 {
            match p
                .receivable_orders(db, scope, &order_companies, &browse_of(&self.list))
                .await
            {
                Ok(page) => {
                    if attempt == 0 && realign(&mut self.list, page.total) {
                        continue;
                    }
                    self.total = page.total;
                    self.orders = page.rows;
                }
                Err(Error::Forbidden | Error::NotFound) => self.read_failed = !self.no_companies,
                Err(e) => return Err(e),
            }
            break;
        }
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
                self.list.apply_filters(&posted);
            }
            "clear_search" => self.list.reset_filters(),
            "page" => self
                .list
                .put_page(payload.get("page").and_then(Value::as_str)),
            "orders_grid" => {
                self.columns.handle_sort(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                    &mut self.list,
                );
            }
            "receipt_form" => self.draft.read_form(payload),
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
                self.draft.read_form(payload);
                let mut input = self.draft.input(order_id);
                input.delivery_notice_id = self.notice.as_ref().map(|notice| notice.id);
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
    fn empty(&self) -> Result<EmptyState> {
        let list = self
            .listable_company
            .map(|company| format!("{ORDERS_PATH}?company={company}"));
        let empty = if self.no_companies {
            EmptyState::missing(
                "No company is open to you for receiving goods.",
                "Ask an administrator for access.",
            )
        } else if self.read_failed {
            EmptyState::missing("The purchase orders could not be read.", "Try again.")
        } else if !self.list.search.trim().is_empty() {
            EmptyState::missing("No sent or partly received order matches this search.", "")
        } else if list.is_some() {
            EmptyState::missing("No orders to receive", "")
        } else {
            EmptyState::missing(
                "No orders to receive",
                "Ask Purchasing to check that the order was sent or released.",
            )
        };
        if self.no_companies || self.read_failed {
            return Ok(empty.id("order-picker-empty"));
        }
        let mut actions = Html::EMPTY;
        if !self.list.search.trim().is_empty() {
            actions.push(&render(&Button {
                id: "order-picker-clear",
                event: "clear_search",
                button_type: "button",
                body: Html::text("Clear search"),
                ..Button::default()
            })?);
        }
        if let Some(href) = list {
            actions.push(&render(&Button {
                id: "order-picker-orders",
                href: &href,
                body: Html::text("View purchase orders"),
                ..Button::default()
            })?);
        }
        Ok(empty.id("order-picker-empty").action(actions))
    }

    fn company(&self, id: i64) -> &str {
        self.companies
            .iter()
            .find(|company| company.id == id)
            .map_or("", |company| &company.name)
    }

    fn query(&self, order: Option<i64>) -> HashMap<String, String> {
        let mut query = self.list.to_params();
        query.extend(self.columns.to_params());
        if let Some(id) = order {
            query.insert("order".into(), id.to_string());
            if let Some(notice) = self.notice_id.filter(|_| Some(id) == self.order_id) {
                query.insert("notice".into(), notice.to_string());
            }
        }
        query
    }

    fn table(&self) -> Result<Html> {
        let visible = self.columns.visible_ids();
        let rows = self
            .orders
            .iter()
            .map(|order| {
                let link = render(&RecordLink {
                    workspace: false,
                    kind: crate::MODULE,
                    record_id: &order.id.to_string(),
                    href: &params::address(RECEIVE_PATH, &self.query(Some(order.id))),
                    class: "text-link underline underline-offset-2",
                    body: Html::text(&format!("Receive PO #{}", order.order_number)),
                })?;
                let kind = if order.status == OrderStatus::Sent {
                    BadgeKind::Success
                } else {
                    BadgeKind::Warning
                };
                let mut row = FlexRow::new(order.id.to_string())
                    .slot("supplier", Html::text(&order.supplier_name))
                    .slot(
                        "reference",
                        Html::text(order.reference.as_deref().unwrap_or("—")),
                    )
                    .slot("company", Html::text(self.company(order.company_id)))
                    .slot(
                        "status",
                        render(&Badge::status(kind, &label(order.status.as_str())))?,
                    );
                // Keep the only way into the form when someone hides Order.
                if visible.contains(&"number") {
                    row = row.slot("number", link);
                } else if let Some(cell) = visible.first().and_then(|key| row.slots.get_mut(*key)) {
                    cell.push(&Html::text(" · "));
                    cell.push(&link);
                }
                Ok(row)
            })
            .collect::<Result<_>>()?;
        paged_table(
            TABLE,
            "Open purchase orders",
            "orders_grid",
            &self.columns,
            &self.list,
            rows,
            &["number", "status", "reference", "supplier", "company"],
            self.total,
            self.empty()?,
        )
    }

    /// The notice this receipt will name, or why the one asked for is not used.
    fn notice_fact(&self) -> Result<Html> {
        let Some(notice) = &self.notice else {
            return Ok(if self.notice_id.is_some() && self.order.is_some() {
                Html::text(
                    "The delivery notice in this link no longer awaits goods, so this receipt names none.",
                )
            } else {
                Html::EMPTY
            });
        };
        render(&RecordLink {
            workspace: false,
            kind: bilibi_supply_chain_purchasing::MODULE,
            record_id: &notice.id.to_string(),
            href: &bilibi_supply_chain_purchasing::delivery_notice_path(notice.id),
            class: "text-link underline underline-offset-2",
            body: Html::text(&match &notice.reference {
                Some(number) => {
                    format!("Notice #{} · Delivery order {number}", notice.notice_number)
                }
                None => format!("Notice #{}", notice.notice_number),
            }),
        })
    }

    pub(super) fn render(&self) -> Result<String> {
        let choosing = self.can_manage && self.order.is_none();
        let editor = if let Some(order) = &self.order {
            let files = render(
                &self
                    .uploads
                    .input(UPLOAD_FILES, "receipt-files")
                    .label("Photos or files")
                    .wrapper_class("mt-4 mb-4"),
            )?;
            self.draft.render(order, &self.today, Some(files))?
        } else {
            Html::EMPTY
        };
        let orders_href = params::address(RECEIVE_PATH, &self.query(None));
        View {
            flash: self.flash.map(),
            back: render(&BackLink {
                href: if self.order.is_some() { &orders_href } else { RECEIPTS_PATH },
                title: if self.order.is_some() { "Back to open orders" } else { "Back to goods receipts" },
                ..BackLink::default()
            })?,
            can_manage: self.can_manage,
            search: if choosing {
                render(&FilterToolbar::new("order-filters", vec![ToolbarControl::search(
                    "order-search", "search", "Search purchase orders", &self.list.search,
                    "Order number, reference or supplier",
                )]))?
            } else { Html::EMPTY },
            orders: if choosing { self.table()? } else { Html::EMPTY },
            order: self.order.as_ref(),
            company: self.order.as_ref().map_or("", |order| self.company(order.company_id)),
            notice: self.notice_fact()?,
            editor,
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
                    self.list = ListState::parse(q, SPEC.clone()).map_err(|_| Error::Internal)?;
                    self.columns.from_params(q);
                    let next = chosen(q);
                    if next != self.order_id {
                        self.draft = ReceiptDraft::default();
                        let _ = self.uploads.consume(UPLOAD_FILES);
                    }
                    self.order_id = next;
                    self.notice_id = chosen_notice(q);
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
                query: self.query(self.order_id),
                rows: self.orders.len(),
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

fn chosen_notice(query: &HashMap<String, String>) -> Option<i64> {
    params::positive_id(query.get("notice").map(String::as_str))
}
