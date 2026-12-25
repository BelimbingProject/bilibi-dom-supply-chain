//! The supplier and forwarder portal pages (`/portal/supply-chain/...`),
//! served to a signed-in customer with its `PortalScope`. Nothing here takes
//! a party or company id from the request: the facade resolves the customer's
//! party from the proof, and every page asks the same facade for its rows.
//!
//! A page checks its portal capability again on every write-shaped event;
//! the facade checks it once more and repeats the party binding inside the
//! write's transaction.
mod bills;
mod draft;
use crate::{
    DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, FreightBill, FreightStatus,
    NewDeliveryNotice, Outcome, PortalScope, Purchasing, Refusal,
};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    upload::{UploadSpec, Uploads},
    Badge, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, Combobox, EmptyState, Fact,
    Facts, FlashGroup, FlexRow, FlexTable, Form, Header, Html,
};
use draft::Draft;
use std::collections::{hash_map::Entry, HashMap};

const LIMIT: i64 = 200;

pub(crate) struct PortalPages {
    purchasing: Purchasing,
    _display: std::sync::Arc<bilibi_datetime::DisplayPolicy>,
}

impl PortalPages {
    pub(crate) fn new(
        purchasing: Purchasing,
        display: std::sync::Arc<bilibi_datetime::DisplayPolicy>,
    ) -> Self {
        Self {
            purchasing,
            _display: display,
        }
    }
}

fn render(fragment: &impl askama::Template) -> Result<Html> {
    Html::render(fragment).map_err(|_| Error::Internal)
}

fn t(value: impl ToString) -> Html {
    Html::text(&value.to_string())
}

fn posted(payload: &serde_json::Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn table(id: &str, caption: &str, columns: &[(&str, &str)], rows: Vec<FlexRow>) -> Result<Html> {
    let list = bilibi_ui::ListColumns::mount(
        id,
        columns
            .iter()
            .map(|(id, label)| {
                let column = BuiltinColumn::new(id, label);
                match *id {
                    "quantity" | "received" | "announced" | "open" | "amount" | "total" => {
                        column.right()
                    }
                    _ => column,
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)?;
    let mut table = FlexTable::new(id, list.flex_columns(), rows);
    table.phone_columns = match id {
        "portal-order-lines" => vec!["description", "quantity", "received", "announced", "open"],
        "portal-notice-lines" => vec!["description", "quantity", "open", "unit"],
        "portal-orders-table" => vec!["number", "status", "currency", "total", "expected"],
        _ => Vec::new(),
    };
    table.caption = caption;
    table.framed = false;
    render(&table)
}

fn delivery_badge(status: DeliveryStatus) -> Result<Html> {
    let kind = match status {
        DeliveryStatus::Submitted => BadgeKind::Warning,
        DeliveryStatus::Accepted => BadgeKind::Success,
        DeliveryStatus::Rejected | DeliveryStatus::Cancelled => BadgeKind::Danger,
        DeliveryStatus::Draft => BadgeKind::Neutral,
    };
    render(&Badge::status(kind, &super::orders::label(status.as_str())))
}

fn freight_badge(status: FreightStatus) -> Result<Html> {
    let kind = match status {
        FreightStatus::Submitted => BadgeKind::Warning,
        FreightStatus::Accepted => BadgeKind::Success,
        FreightStatus::Rejected => BadgeKind::Danger,
        FreightStatus::Draft => BadgeKind::Neutral,
    };
    render(&Badge::status(kind, &super::orders::label(status.as_str())))
}

struct PortalPage {
    purchasing: Purchasing,
    operation: &'static str,
    id: i64,
    orders: Vec<crate::Order>,
    buyers: HashMap<i64, String>,
    /// Today where each ordering company is.
    today: HashMap<i64, jiff::civil::Date>,
    order: Option<crate::SupplierOrder>,
    notices: Vec<DeliveryNotice>,
    notice: Option<DeliveryNotice>,
    bills: Vec<FreightBill>,
    shipments: Vec<DeliveryNotice>,
    uploads: Uploads,
    can_manage: bool,
    selected_bill: Option<i64>,
    edits: HashMap<i64, Draft>,
    currency: Combobox,
    redirect: Option<String>,
    flash: super::Flash,
    form: Draft,
}

impl PortalPage {
    fn new(purchasing: Purchasing, operation: &'static str, id: i64) -> Self {
        Self {
            purchasing,
            operation,
            id,
            orders: Vec::new(),
            buyers: HashMap::new(),
            today: HashMap::new(),
            order: None,
            notices: Vec::new(),
            notice: None,
            bills: Vec::new(),
            shipments: Vec::new(),
            uploads: Uploads::new(DeliveryDocumentKind::ALL.map(|kind| {
                UploadSpec::new(kind.as_str(), bilibi_ui::upload::MAX_FILE_SIZE)
                    .accept(["application/pdf", ".pdf"])
            })),
            can_manage: false,
            selected_bill: None,
            edits: HashMap::new(),
            currency: Combobox::default(),
            redirect: None,
            flash: super::Flash::default(),
            form: Draft::default(),
        }
    }

    /// Today where the order's company is.
    fn today_of(&self, order: &crate::Order) -> jiff::civil::Date {
        self.today
            .get(&order.company_id)
            .copied()
            .unwrap_or_default()
    }

    fn qualified(&self, company: i64, reference: String) -> String {
        match self.buyers.get(&company) {
            Some(buyer) => format!("{reference} · {buyer}"),
            None => reference,
        }
    }

    fn forwarder(notice: &DeliveryNotice) -> Html {
        match (&notice.forwarder_name, &notice.forwarder_code) {
            (Some(name), Some(code)) => t(format!("{name} ({code})")),
            (Some(name), None) => t(name),
            (_, Some(code)) => t(code),
            _ => t("Not assigned"),
        }
    }

    fn back() -> Result<Html> {
        render(&bilibi_ui::BackLink {
            id: "portal-orders-back",
            href: "/portal/supply-chain/orders",
            title: "Purchase orders",
            class: "",
        })
    }

    async fn load(&mut self, db: &Db, portal: &PortalScope) -> Result<()> {
        match self.operation {
            "orders" => {
                self.orders = self.purchasing.portal_supplier_orders(db, portal).await?;
                self.notices = self
                    .purchasing
                    .portal_supplier_notices(db, portal, LIMIT)
                    .await?;
            }
            "order" => {
                self.order = self
                    .purchasing
                    .portal_supplier_order(db, portal, self.id)
                    .await?;
            }
            "notice" => {
                self.notice = self
                    .purchasing
                    .portal_supplier_notice(db, portal, self.id)
                    .await?;
            }
            "bills" => {
                self.shipments = self
                    .purchasing
                    .portal_forwarder_notices(db, portal, LIMIT)
                    .await?;
                self.bills = self
                    .purchasing
                    .portal_forwarder_bills(db, portal, LIMIT)
                    .await?;
            }
            _ => return Err(Error::NotFound),
        }
        self.buyers =
            crate::delivery_portal::buyers(&self.purchasing, db, portal, self.operation == "bills")
                .await?;
        if self.operation != "orders" {
            let client = db.get().await?;
            let permission = if self.operation == "bills" {
                crate::contributions::PORTAL_FORWARDER_MANAGE
            } else {
                crate::contributions::PORTAL_SUPPLIER_MANAGE
            };
            self.can_manage =
                bilibi_authz::holds_proof(&**client, portal.scope(), permission).await?;
            if self.operation == "bills" && self.can_manage {
                self.currency = crate::request_approval::currencies()?
                    .combobox(
                        &**client,
                        portal.scope(),
                        "bill-currency",
                        "currency_code",
                        "Currency",
                    )
                    .await?;
            }
        }
        for company in self
            .orders
            .iter()
            .chain(self.order.iter().map(|detail| &detail.order))
            .map(|o| o.company_id)
        {
            if let Entry::Vacant(entry) = self.today.entry(company) {
                entry.insert(super::today(db, portal.scope().tenant(), Some(company)).await?);
            }
        }
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut Db,
        portal: &PortalScope,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let kind = payload
            .get("type")
            .and_then(serde_json::Value::as_str)
            .ok_or(Error::Invalid)?;
        let manage = match kind {
            "create_notice" | "save_notice" | "cancel_notice" | "upload_document" => {
                Some(crate::contributions::PORTAL_SUPPLIER_MANAGE)
            }
            "create_bill" | "update_bill" => Some(crate::contributions::PORTAL_FORWARDER_MANAGE),
            _ => None,
        };
        if let Some(permission) = manage {
            let client = db.get().await?;
            crate::delivery_portal::reprove(&self.purchasing, &**client, portal, permission)
                .await?;
        }
        match kind {
            "create_notice" if self.operation == "order" => {
                self.form = Draft::posted(payload);
                let input = NewDeliveryNotice {
                    order_id: self.id,
                    reference: posted(payload, "reference"),
                    expected_on: posted(payload, "expected_on"),
                    notes: posted(payload, "notes"),
                    lines: self.form.lines(),
                };
                let outcome = self
                    .purchasing
                    .portal_create_notice(db, portal, &input)
                    .await?;
                if let Outcome::Saved(notice) = &outcome {
                    self.redirect = Some(format!("/portal/supply-chain/notices/{}", notice.id));
                }
                self.report(outcome);
            }
            "save_notice" if self.operation == "notice" => {
                self.form = Draft::posted(payload);
                let changes = self.form.changes();
                let outcome = if posted(payload, "action") == "submit" {
                    self.purchasing
                        .portal_submit_notice(db, portal, self.id, &changes)
                        .await?
                } else {
                    self.purchasing
                        .portal_update_notice(db, portal, self.id, &changes)
                        .await?
                };
                self.report(outcome);
            }
            "cancel_notice" if self.operation == "notice" => {
                let outcome = self
                    .purchasing
                    .portal_cancel_notice(db, portal, self.id)
                    .await?;
                self.report(outcome);
            }
            "upload_document" if self.operation == "notice" => {
                let document = DeliveryDocumentKind::parse(&posted(payload, "document_kind"))
                    .ok_or(Error::Invalid)?;
                let Some(file) = self.uploads.consume(document.as_str()).into_iter().next() else {
                    self.flash.error("Choose a PDF first.");
                    return Ok(());
                };
                match self
                    .purchasing
                    .portal_upload_notice_document(
                        db,
                        portal,
                        self.id,
                        document,
                        bilibi_media::Upload {
                            filename: file.name,
                            bytes: file.bytes,
                        },
                    )
                    .await
                {
                    Ok(outcome) => {
                        Self::feedback(&mut self.flash, &mut Draft::default(), outcome);
                    }
                    Err(Error::Refused(message)) => self.flash.error(message),
                    Err(error) => return Err(error),
                }
            }
            "create_bill" if self.operation == "bills" => {
                self.create_bill(db, portal, payload).await?
            }
            "update_bill" if self.operation == "bills" => {
                self.edit_bill(db, portal, payload).await?
            }
            "bill_fields" if self.operation == "bills" => {
                // Switching the selected row must not discard another bill's work.
                let id = posted(payload, "bill_id")
                    .parse()
                    .map_err(|_| Error::Invalid)?;
                if self.bills.iter().any(|bill| bill.id == id) {
                    self.edits.insert(id, Draft::posted(payload));
                }
            }
            "open_bill" if self.operation == "bills" => {
                self.selected_bill = posted(payload, "bill_id").parse().ok();
            }
            "clear-flash" => self
                .flash
                .clear(payload.get("key").and_then(serde_json::Value::as_str)),
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn report<T: Named>(&mut self, outcome: Outcome<T>) {
        Self::feedback(&mut self.flash, &mut self.form, outcome);
    }

    fn feedback<T: Named>(flash: &mut super::Flash, form: &mut Draft, outcome: Outcome<T>) {
        match outcome {
            Outcome::Saved(value) => {
                flash.success(format!("{} #{} saved.", value.noun(), value.number()));
                *form = Draft::default();
            }
            Outcome::Refused(Refusal::Invalid(errors)) => {
                form.refused(errors);
                flash.error("Check the values entered.");
            }
            Outcome::Refused(refusal) => flash.error(refusal.text()),
            Outcome::CompanyArchived => flash.error("This company is archived and read-only."),
        }
    }
}

/// The number and name a saved record reports.
trait Named {
    fn number(&self) -> i64;
    fn noun(&self) -> &'static str;
}
impl Named for DeliveryNotice {
    fn number(&self) -> i64 {
        self.notice_number
    }
    fn noun(&self) -> &'static str {
        "Delivery notice"
    }
}
impl Named for FreightBill {
    fn number(&self) -> i64 {
        self.bill_number
    }
    fn noun(&self) -> &'static str {
        "Freight bill"
    }
}

impl LiveState<PortalScope, Error> for PortalPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, PortalScope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            if let LiveInput::Event(payload) = request.input {
                self.event(request.db, request.scope, payload).await?;
                if !matches!(
                    posted(payload, "type").as_str(),
                    "clear-flash" | "open_bill" | "bill_fields"
                ) {
                    notice = self.flash.0.clone();
                }
            }
            if let Some(redirect) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(redirect),
                    flash: notice,
                    ..LiveBody::default()
                });
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                notice,
                ..LiveBody::default()
            })
        })
    }

    fn uploads(&mut self) -> Option<&mut Uploads> {
        self.can_upload().then_some(&mut self.uploads)
    }
}

impl PortalPage {
    fn render(&self) -> Result<String> {
        let mut body = render(&FlashGroup {
            id: "portal-flash-group",
            flash: self.flash.map(),
        })?;
        body.push(&match self.operation {
            "orders" => self.orders_view()?,
            "order" => self.order_view()?,
            "notice" => self.notice_view()?,
            "bills" => self.bills_view()?,
            _ => return Err(Error::NotFound),
        });
        render(&bilibi_ui::Page {
            id: "portal-supply-chain-page",
            variant: bilibi_ui::PageVariant::Detail,
            body,
            ..bilibi_ui::Page::default()
        })
        .map(|html| html.as_str().to_owned())
    }

    fn orders_view(&self) -> Result<Html> {
        let mut body = render(&Header {
            title: t("Purchase orders"),
            ..Header::default()
        })?;
        let display = DisplayContext::anonymous();
        let rows = self
            .orders
            .iter()
            .map(|order| {
                let row = FlexRow::new(order.id.to_string())
                    .slot(
                        "number",
                        Html::render(&Button {
                            href: &format!("/portal/supply-chain/orders/{}", order.id),
                            body: t(self.qualified(
                                order.company_id,
                                format!("PO #{}", order.order_number),
                            )),
                            ..Button::default()
                        })
                        .map_err(|_| Error::Internal)?,
                    )
                    .slot("status", super::orders::badge(order.status)?)
                    .slot("currency", t(&order.currency_code))
                    .slot(
                        "total",
                        t(bilibi_locale::money(order.total, order.minor_units)),
                    );
                super::lists::with_expected(row, &display, order, self.today_of(order))
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-orders-table",
            "Open purchase orders",
            &[
                ("number", "Order"),
                ("status", "Status"),
                ("currency", "Currency"),
                ("total", "Total"),
                ("expected", "Expected"),
            ],
            rows,
            "No open purchase orders.",
        )?);
        let rows = self
            .notices
            .iter()
            .map(|notice| {
                Ok(FlexRow::new(notice.id.to_string())
                    .slot(
                        "number",
                        Html::render(&Button {
                            href: &format!("/portal/supply-chain/notices/{}", notice.id),
                            body: t(format!("Notice #{}", notice.notice_number)),
                            ..Button::default()
                        })
                        .map_err(|_| Error::Internal)?,
                    )
                    .slot(
                        "order",
                        t(self
                            .qualified(notice.company_id, format!("PO #{}", notice.order_number))),
                    )
                    .slot("status", delivery_badge(notice.status)?)
                    .slot("forwarder", Self::forwarder(notice)))
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-notices-table",
            "Your delivery notices",
            &[
                ("number", "Notice"),
                ("order", "Order"),
                ("status", "Status"),
                ("forwarder", "Forwarder"),
            ],
            rows,
            "No delivery notices yet.",
        )?);
        Ok(body)
    }

    fn order_view(&self) -> Result<Html> {
        let Some(crate::SupplierOrder { order, balances }) = &self.order else {
            return render(&EmptyState::missing(
                "This purchase order is not available.",
                "It may belong to another supplier, or the link is out of date.",
            ));
        };
        let display = DisplayContext::anonymous();
        let mut body = render(&Header {
            title: t(self.qualified(
                order.company_id,
                format!("Purchase order #{}", order.order_number),
            )),
            actions: Self::back()?,
            ..Header::default()
        })?;
        body.push(&render(&Facts {
            id: "portal-order-facts",
            items: vec![
                Fact {
                    title: "Status",
                    id: "portal-order-status",
                    value: super::orders::badge(order.status)?,
                },
                Fact {
                    title: "Currency",
                    id: "portal-order-currency",
                    value: t(&order.currency_code),
                },
                Fact {
                    title: "Total",
                    id: "portal-order-total",
                    value: t(bilibi_locale::money(order.total, order.minor_units)),
                },
                Fact {
                    title: "Expected",
                    id: "portal-order-expected",
                    value: super::lists::expected_delivery(&display, order, self.today_of(order))?,
                },
            ],
        })?);
        let rows = order
            .lines
            .iter()
            .map(|line| {
                let balance = balances.get(&line.id).ok_or(Error::Internal)?;
                Ok(
                    FlexRow::new(line.id.to_string())
                        .slot("number", t(line.line_number.to_string()))
                        .slot(
                            "description",
                            t(format!("{} ({})", line.description, line.unit)),
                        )
                        .slot("quantity", t(super::format_qty(line.quantity)))
                        .slot("received", t(super::format_qty(line.received_quantity)))
                        .slot("announced", t(super::format_qty(balance.announced)))
                        .slot("open", t(super::format_qty(balance.available))),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-order-lines",
            "Order lines",
            &[
                ("number", "#"),
                ("description", "Description"),
                ("quantity", "Ordered"),
                ("received", "Received"),
                ("announced", "On notices"),
                ("open", "Open"),
            ],
            rows,
            "No lines.",
        )?);
        if !self.can_manage {
            return Ok(body);
        }
        // A create form with one quantity box per open line.
        let mut form = Html::EMPTY;
        for line in &order.lines {
            let open = balances.get(&line.id).ok_or(Error::Internal)?.available;
            if !open.is_zero()
                || !self
                    .form
                    .value(&format!("line[{}]", line.id), "")
                    .is_empty()
            {
                form.push(&self.form.quantity(
                    line.id,
                    line.line_number,
                    &line.description,
                    open,
                    "",
                )?);
            }
        }
        if form.is_empty() {
            return Ok(body);
        }
        form.push(&self.form.header(None)?);
        body.push(&render(&Card {
            id: "portal-order-notice",
            body: render(&Form {
                id: "portal-order-notice-form",
                event: "create_notice",
                body: form,
                actions: render(&Button {
                    id: "notice-create",
                    variant: ButtonVariant::Primary,
                    button_type: "submit",
                    body: t("Create draft notice"),
                    ..Button::default()
                })?,
                ..Form::default()
            })?,
            ..Card::default()
        })?);
        Ok(body)
    }

    fn can_upload(&self) -> bool {
        self.can_manage
            && self
                .notice
                .as_ref()
                .is_some_and(|n| n.status == DeliveryStatus::Draft)
    }

    fn notice_view(&self) -> Result<Html> {
        let Some(notice) = &self.notice else {
            return render(&EmptyState::missing(
                "This delivery notice is not available.",
                "It may belong to another supplier, or the link is out of date.",
            ));
        };
        let mut body = render(&Header {
            title: t(self.qualified(
                notice.company_id,
                format!("Delivery notice #{}", notice.notice_number),
            )),
            actions: Self::back()?,
            ..Header::default()
        })?;
        let mut facts = Facts {
            id: "portal-notice-facts",
            items: vec![
                Fact {
                    title: "Order",
                    id: "portal-notice-order",
                    value: t(format!("PO #{}", notice.order_number)),
                },
                Fact {
                    title: "Status",
                    id: "portal-notice-status",
                    value: delivery_badge(notice.status)?,
                },
                Fact {
                    title: "Forwarder",
                    id: "portal-notice-forwarder",
                    value: Self::forwarder(notice),
                },
            ],
        };
        if !self.can_upload() {
            for (title, id, value) in [
                (
                    "Reference",
                    "portal-notice-reference",
                    notice.reference.clone(),
                ),
                (
                    "Expected on",
                    "portal-notice-expected",
                    notice
                        .expected_on
                        .as_deref()
                        .map(|date| super::format_date(&DisplayContext::anonymous(), date)),
                ),
                ("Notes", "portal-notice-notes", notice.notes.clone()),
            ] {
                if let Some(value) = value {
                    facts.items.push(Fact {
                        title,
                        id,
                        value: t(value),
                    });
                }
            }
        }
        body.push(&render(&facts)?);
        let rows = notice
            .lines
            .iter()
            .map(|line| {
                FlexRow::new(line.id.to_string())
                    .slot("number", t(line.line_number.to_string()))
                    .slot("description", t(&line.description))
                    .slot("quantity", t(super::format_qty(line.quantity)))
                    .slot("open", t(super::format_qty(line.open)))
                    .slot("unit", t(&line.unit))
            })
            .collect::<Vec<_>>();
        body.push(&self.table_or_empty(
            "portal-notice-lines",
            "Delivery notice lines",
            &[
                ("number", "#"),
                ("description", "Description"),
                (
                    "quantity",
                    if self.can_upload() {
                        "Saved quantity"
                    } else {
                        "Quantity"
                    },
                ),
                ("open", "Open"),
                ("unit", "Unit"),
            ],
            rows,
            "No lines.",
        )?);
        if self.can_upload() {
            let mut form = Html::EMPTY;
            for line in &notice.lines {
                form.push(&self.form.quantity(
                    line.order_line_id,
                    line.line_number,
                    &line.description,
                    line.open,
                    &line.quantity.normalize().to_string(),
                )?);
            }
            form.push(&self.form.header(Some(notice))?);
            let mut actions = render(&Button {
                id: "notice-save",
                button_type: "submit",
                body: t("Save draft"),
                ..Button::default()
            })?;
            if notice.order_open {
                actions.push(&render(&Button {
                    id: "notice-submit",
                    button_type: "submit",
                    name: "action",
                    value: "submit",
                    variant: ButtonVariant::Primary,
                    body: t("Submit"),
                    ..Button::default()
                })?);
            }
            actions.push(&render(&Button {
                id: "notice-cancel",
                button_type: "button",
                variant: ButtonVariant::Danger,
                event: "cancel_notice",
                body: t("Cancel notice"),
                ..Button::default()
            })?);
            body.push(&render(&Card {
                id: "portal-notice-editor",
                body: render(&Form {
                    id: "portal-notice-lines-form",
                    event: "save_notice",
                    body: form,
                    actions,
                    ..Form::default()
                })?,
                ..Card::default()
            })?);
        }
        body.push(&super::delivery_documents::portal_card(
            notice,
            self.can_upload().then_some(&self.uploads),
        )?);
        Ok(body)
    }

    fn table_or_empty(
        &self,
        id: &str,
        caption: &str,
        columns: &[(&str, &str)],
        rows: Vec<FlexRow>,
        empty: &str,
    ) -> Result<Html> {
        if rows.is_empty() {
            return render(&EmptyState::missing(empty, ""));
        }
        table(id, caption, columns, rows)
    }
}

impl Page<PortalScope, Error> for PortalPages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        Some(match operation {
            "orders" | "order" => "Purchase orders",
            "notice" => "Delivery notice",
            "bills" => "Freight bills",
            _ => return None,
        })
    }

    fn render<'a>(&'a self, request: PageRequest<'a, PortalScope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let portal = request.scope.ok_or(Error::Unauthorized)?;
            if self.title(request.operation).is_none() {
                return Err(Error::NotFound);
            }
            let id = request
                .path
                .get("id")
                .and_then(|id| id.parse().ok())
                .unwrap_or(0);
            let mut page = PortalPage::new(
                self.purchasing.clone(),
                operation_name(request.operation),
                id,
            );
            page.load(request.db, portal).await?;
            Ok(PageBody {
                html: page.render()?,
                live: true,
                title: None,
            })
        })
    }

    fn mount<'a>(
        &'a self,
        request: PageRequest<'a, PortalScope>,
    ) -> MountFuture<'a, PortalScope, Error> {
        Box::pin(async move {
            if self.title(request.operation).is_none() {
                return Ok(None);
            }
            let id = request
                .path
                .get("id")
                .and_then(|id| id.parse().ok())
                .unwrap_or(0);
            Ok(Some(Box::new(PortalPage::new(
                self.purchasing.clone(),
                operation_name(request.operation),
                id,
            ))
                as Box<dyn LiveState<PortalScope, Error>>))
        })
    }
}

fn operation_name(operation: &str) -> &'static str {
    match operation {
        "orders" => "orders",
        "order" => "order",
        "notice" => "notice",
        "bills" => "bills",
        _ => "orders",
    }
}
