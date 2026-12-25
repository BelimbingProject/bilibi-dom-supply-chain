//! The supplier and forwarder portal pages (`/portal/supply-chain/...`),
//! served to a signed-in customer with its `PortalScope`. Nothing here takes
//! a party or company id from the request: the facade resolves the customer's
//! party from the proof, and every page asks the same facade for its rows.
//!
//! A page checks its portal capability again on every write-shaped event;
//! the facade checks it once more and repeats the party binding inside the
//! write's transaction.
use crate::{
    DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, FieldError, FreightBill, FreightStatus,
    NewDeliveryLine, NewDeliveryNotice, NewFreightBill, Outcome, PortalScope, Purchasing, Refusal,
};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    upload::{UploadSpec, Uploads},
    Badge, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, EmptyState, Fact, Facts, Field,
    FlashGroup, FlexRow, FlexTable, Form, Header, Html, InputKind,
};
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
            .map(|(id, label)| BuiltinColumn::new(id, label))
            .collect(),
    )
    .map_err(|_| Error::Internal)?;
    let mut table = FlexTable::new(id, list.flex_columns(), rows);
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
    /// Today where each ordering company is.
    today: HashMap<i64, jiff::civil::Date>,
    order: Option<crate::Order>,
    notices: Vec<DeliveryNotice>,
    notice: Option<DeliveryNotice>,
    bills: Vec<FreightBill>,
    shipments: Vec<DeliveryNotice>,
    uploads: Uploads,
    can_upload: bool,
    redirect: Option<String>,
    flash: super::Flash,
    form: HashMap<String, String>,
    line_errors: Vec<FieldError>,
}

impl PortalPage {
    fn new(purchasing: Purchasing, operation: &'static str, id: i64) -> Self {
        Self {
            purchasing,
            operation,
            id,
            orders: Vec::new(),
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
            can_upload: false,
            redirect: None,
            flash: super::Flash::default(),
            form: HashMap::new(),
            line_errors: Vec::new(),
        }
    }

    /// Today where the order's company is.
    fn today_of(&self, order: &crate::Order) -> jiff::civil::Date {
        self.today
            .get(&order.company_id)
            .copied()
            .unwrap_or_default()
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
                self.notices = self
                    .purchasing
                    .portal_supplier_notices(db, portal, LIMIT)
                    .await?
                    .into_iter()
                    .filter(|notice| Some(notice.order_id) == self.order.as_ref().map(|o| o.id))
                    .collect();
            }
            "notice" => {
                self.notice = self
                    .purchasing
                    .portal_supplier_notice(db, portal, self.id)
                    .await?;
                self.can_upload = match &self.notice {
                    Some(notice) if notice.status == DeliveryStatus::Draft => {
                        let client = db.get().await?;
                        bilibi_authz::holds_proof(
                            &**client,
                            portal.scope(),
                            crate::contributions::PORTAL_SUPPLIER_MANAGE,
                        )
                        .await?
                    }
                    _ => false,
                };
                if let Some(notice) = &self.notice {
                    self.form.insert(
                        "reference".into(),
                        notice.reference.clone().unwrap_or_default(),
                    );
                    self.form.insert(
                        "expected_on".into(),
                        notice.expected_on.clone().unwrap_or_default(),
                    );
                    self.form
                        .insert("notes".into(), notice.notes.clone().unwrap_or_default());
                    for line in &notice.lines {
                        self.form.insert(
                            format!("line[{}]", line.order_line_id),
                            line.quantity.to_string(),
                        );
                    }
                }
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
        for company in self.orders.iter().chain(&self.order).map(|o| o.company_id) {
            if let Entry::Vacant(entry) = self.today.entry(company) {
                entry.insert(super::today(db, portal.scope().tenant(), Some(company)).await?);
            }
        }
        Ok(())
    }

    fn collected_lines(payload: &serde_json::Value) -> Vec<NewDeliveryLine> {
        payload
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| {
                let id = key.strip_prefix("line[")?.strip_suffix(']')?.parse().ok()?;
                let quantity = value.as_str()?.trim();
                (!quantity.is_empty()).then(|| NewDeliveryLine {
                    order_line_id: id,
                    quantity: quantity.to_owned(),
                })
            })
            .collect()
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
        match kind {
            "create_notice" if self.operation == "order" => {
                let input = NewDeliveryNotice {
                    order_id: self.id,
                    reference: posted(payload, "reference"),
                    expected_on: posted(payload, "expected_on"),
                    notes: posted(payload, "notes"),
                    lines: Self::collected_lines(payload),
                };
                let outcome = self
                    .purchasing
                    .portal_create_notice(db, portal, &input)
                    .await?;
                if let Outcome::Saved(notice) = &outcome {
                    self.redirect = Some(format!("/portal/supply-chain/notices/{}", notice.id));
                }
                self.report(outcome)?;
            }
            "save_notice" if self.operation == "notice" => {
                let changes = crate::DeliveryChanges {
                    reference: Some(posted(payload, "reference")),
                    expected_on: Some(posted(payload, "expected_on")),
                    notes: Some(posted(payload, "notes")),
                    lines: Some(Self::collected_lines(payload)),
                };
                let outcome = self
                    .purchasing
                    .portal_update_notice(db, portal, self.id, &changes)
                    .await?;
                self.report(outcome)?;
            }
            "submit_notice" => {
                let outcome = self
                    .purchasing
                    .portal_submit_notice(db, portal, self.id)
                    .await?;
                self.report(outcome)?;
            }
            "cancel_notice" => {
                let outcome = self
                    .purchasing
                    .portal_cancel_notice(db, portal, self.id)
                    .await?;
                self.report(outcome)?;
            }
            "upload_document" if self.operation == "notice" => {
                let live = {
                    let client = db.get().await?;
                    crate::delivery_portal::reprove(
                        &self.purchasing,
                        &**client,
                        portal,
                        crate::contributions::PORTAL_SUPPLIER_MANAGE,
                    )
                    .await?
                };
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
                        &live,
                        self.id,
                        document,
                        bilibi_media::Upload {
                            filename: file.name,
                            bytes: file.bytes,
                        },
                    )
                    .await
                {
                    Ok(outcome) => self.report(outcome)?,
                    Err(Error::Refused(message)) => self.flash.error(message),
                    Err(error) => return Err(error),
                }
            }
            "create_bill" => {
                let input = NewFreightBill {
                    notice_id: payload
                        .get("notice_id")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|id| id.parse().ok())
                        .unwrap_or(0),
                    currency_code: self.field("currency_code"),
                    amount: self.field("amount"),
                    reference: self.field("reference"),
                    notes: self.field("notes"),
                };
                let outcome = self
                    .purchasing
                    .portal_create_freight_bill(db, portal, &input)
                    .await?;
                self.report(outcome)?;
            }
            "submit_bill" => {
                let Some(id) = payload
                    .get("bill_id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| id.parse().ok())
                else {
                    self.flash
                        .error("That freight bill is no longer available.");
                    return Ok(());
                };
                let outcome = self
                    .purchasing
                    .portal_submit_freight_bill(db, portal, id)
                    .await?;
                self.report(outcome)?;
            }
            "update_bill" => {
                let Some(id) = payload
                    .get("bill_id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| id.parse().ok())
                else {
                    self.flash
                        .error("That freight bill is no longer available.");
                    return Ok(());
                };
                let changes = crate::FreightChanges {
                    currency_code: Some(posted(payload, "currency_code")),
                    amount: Some(posted(payload, "amount")),
                    reference: Some(posted(payload, "reference")),
                    notes: Some(posted(payload, "notes")),
                };
                let outcome = self
                    .purchasing
                    .portal_update_freight_bill(db, portal, id, &changes)
                    .await?;
                self.report(outcome)?;
            }
            "clear-flash" => self
                .flash
                .clear(payload.get("key").and_then(serde_json::Value::as_str)),
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn field(&self, key: &str) -> String {
        self.form.get(key).cloned().unwrap_or_default()
    }

    fn report<T>(&mut self, outcome: Outcome<T>) -> Result<()>
    where
        T: Named,
    {
        match outcome {
            Outcome::Saved(value) => {
                self.flash
                    .success(format!("{} #{} saved.", value.noun(), value.number()));
                self.line_errors.clear();
            }
            Outcome::Refused(Refusal::Invalid(errors)) => {
                self.line_errors = errors;
                self.flash.error("Check the values entered.");
            }
            Outcome::Refused(refusal) => self.flash.error(refusal.text()),
            Outcome::CompanyArchived => self.flash.error("This company is archived and read-only."),
        }
        Ok(())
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
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(_) => {}
                LiveInput::Event(payload) => self.event(request.db, request.scope, payload).await?,
            }
            if let Some(redirect) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(redirect),
                    ..LiveBody::default()
                });
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                ..LiveBody::default()
            })
        })
    }

    fn uploads(&mut self) -> Option<&mut Uploads> {
        self.can_upload.then_some(&mut self.uploads)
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
                            body: t(format!("PO #{}", order.order_number)),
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
                            body: t(format!("ASN-{}", notice.notice_number)),
                            ..Button::default()
                        })
                        .map_err(|_| Error::Internal)?,
                    )
                    .slot("order", t(format!("PO #{}", notice.order_number)))
                    .slot("status", delivery_badge(notice.status)?)
                    .slot(
                        "forwarder",
                        t(notice.forwarder_code.as_deref().unwrap_or("")),
                    ))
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
        let Some(order) = &self.order else {
            return render(&EmptyState::missing(
                "This purchase order is not available.",
                "It may belong to another supplier, or the link is out of date.",
            ));
        };
        let display = DisplayContext::anonymous();
        let mut body = render(&Header {
            title: t(format!("Purchase order #{}", order.order_number)),
            subtitle: "What we ordered and what you have sent.",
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
                let open =
                    (line.quantity - line.received_quantity).max(rust_decimal::Decimal::ZERO);
                FlexRow::new(line.id.to_string())
                    .slot("number", t(line.line_number.to_string()))
                    .slot("description", t(&line.description))
                    .slot("quantity", t(super::format_qty(line.quantity)))
                    .slot("received", t(super::format_qty(line.received_quantity)))
                    .slot("open", t(super::format_qty(open)))
                    .slot("unit", t(&line.unit))
            })
            .collect::<Vec<_>>();
        body.push(&self.table_or_empty(
            "portal-order-lines",
            "Order lines",
            &[
                ("number", "#"),
                ("description", "Description"),
                ("quantity", "Ordered"),
                ("received", "Received"),
                ("open", "Open"),
                ("unit", "Unit"),
            ],
            rows,
            "No lines.",
        )?);
        // A create form with one quantity box per open line.
        let fields: Vec<Html> = order
            .lines
            .iter()
            .filter(|line| line.quantity > line.received_quantity)
            .map(|line| {
                render(
                    &Field::named(format!("line[{}]", line.id))
                        .id(format!("notice-line-{}", line.id))
                        .label(format!("Line {} · {}", line.line_number, line.description))
                        .hint(format!(
                            "Open quantity {}",
                            super::format_qty(line.quantity - line.received_quantity)
                        ))
                        .kind(InputKind::Text)
                        .value(self.field(&format!("line[{}]", line.id))),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let mut form = Html::EMPTY;
        for field in fields {
            form.push(&field);
        }
        form.push(&render(
            &Field::named("reference")
                .id("notice-reference")
                .label("Reference")
                .value(self.field("reference")),
        )?);
        form.push(&render(
            &Field::named("expected_on")
                .id("notice-expected")
                .label("Expected on")
                .kind(InputKind::Date)
                .value(self.field("expected_on")),
        )?);
        form.push(&render(
            &Field::named("notes")
                .id("notice-notes")
                .label("Notes")
                .value(self.field("notes")),
        )?);
        body.push(&render(&Card {
            id: "portal-order-notice",
            body: render(&Form {
                id: "portal-order-notice-form",
                event: "create_notice",
                body: form,
                actions: render(&Button {
                    id: "notice-create",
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

    fn notice_view(&self) -> Result<Html> {
        let Some(notice) = &self.notice else {
            return render(&EmptyState::missing(
                "This delivery notice is not available.",
                "It may belong to another supplier, or the link is out of date.",
            ));
        };
        let mut body = render(&Header {
            title: t(format!("Delivery notice #{}", notice.notice_number)),
            ..Header::default()
        })?;
        body.push(&render(&Facts {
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
                    value: t(notice.forwarder_code.as_deref().unwrap_or("Not assigned")),
                },
            ],
        })?);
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
                ("quantity", "Quantity"),
                ("open", "Open"),
                ("unit", "Unit"),
            ],
            rows,
            "No lines.",
        )?);
        if notice.status == DeliveryStatus::Draft {
            let mut form = Html::EMPTY;
            for line in &notice.lines {
                form.push(&render(
                    &Field::named(format!("line[{}]", line.order_line_id))
                        .id(format!("notice-line-{}", line.order_line_id))
                        .label(format!("Line {} · {}", line.line_number, line.description))
                        .hint(format!("Open quantity {}", super::format_qty(line.open)))
                        .value(self.field(&format!("line[{}]", line.order_line_id))),
                )?);
            }
            form.push(&render(
                &Field::named("reference")
                    .id("notice-reference")
                    .label("Reference")
                    .value(self.field("reference")),
            )?);
            form.push(&render(
                &Field::named("expected_on")
                    .id("notice-expected")
                    .label("Expected on")
                    .kind(InputKind::Date)
                    .value(self.field("expected_on")),
            )?);
            form.push(&render(
                &Field::named("notes")
                    .id("notice-notes")
                    .label("Notes")
                    .value(self.field("notes")),
            )?);
            let mut actions = render(&Button {
                id: "notice-save",
                button_type: "submit",
                body: t("Save lines"),
                ..Button::default()
            })?;
            actions.push(&render(&Button {
                id: "notice-submit",
                button_type: "button",
                event: "submit_notice",
                body: t("Submit"),
                ..Button::default()
            })?);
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
            self.can_upload.then_some(&self.uploads),
        )?);
        Ok(body)
    }

    fn bills_view(&self) -> Result<Html> {
        let mut body = render(&Header {
            title: t("Freight bills"),
            subtitle: "The shipments assigned to you, and the bills you raised.",
            ..Header::default()
        })?;
        let rows = self
            .shipments
            .iter()
            .map(|notice| {
                Ok(FlexRow::new(notice.id.to_string())
                    .slot("number", t(format!("ASN-{}", notice.notice_number)))
                    .slot("order", t(format!("PO #{}", notice.order_number)))
                    .slot("status", delivery_badge(notice.status)?))
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-shipments",
            "Assigned shipments",
            &[
                ("number", "Shipment"),
                ("order", "Order"),
                ("status", "Status"),
            ],
            rows,
            "No shipments assigned to you yet.",
        )?);
        let mut bills_form = Html::EMPTY;
        if !self.shipments.is_empty() {
            bills_form.push(&render(
                &Field::named("notice_id")
                    .id("bill-notice")
                    .label("Shipment")
                    .kind(InputKind::Select)
                    .options(
                        self.shipments
                            .iter()
                            .map(|notice| {
                                bilibi_ui::Choice::new(
                                    format!("ASN-{}", notice.notice_number),
                                    notice.id.to_string(),
                                )
                            })
                            .collect(),
                    ),
            )?);
            bills_form.push(&render(
                &Field::named("currency_code")
                    .id("bill-currency")
                    .label("Currency")
                    .value(self.field("currency_code")),
            )?);
            bills_form.push(&render(
                &Field::named("amount")
                    .id("bill-amount")
                    .label("Amount")
                    .value(self.field("amount")),
            )?);
            bills_form.push(&render(
                &Field::named("reference")
                    .id("bill-reference")
                    .label("Reference")
                    .value(self.field("reference")),
            )?);
            bills_form.push(&render(
                &Field::named("notes")
                    .id("bill-notes")
                    .label("Notes")
                    .value(self.field("notes")),
            )?);
            bills_form.push(&render(&Button {
                id: "bill-create",
                button_type: "button",
                event: "create_bill",
                body: t("Create draft bill"),
                ..Button::default()
            })?);
            body.push(&render(&Card {
                id: "portal-bill-editor",
                body: bills_form,
                ..Card::default()
            })?);
        }
        let rows = self
            .bills
            .iter()
            .map(|bill| {
                let mut row = FlexRow::new(bill.id.to_string())
                    .slot("number", t(format!("FB-{}", bill.bill_number)))
                    .slot("shipment", t(format!("ASN-{}", bill.notice_number)))
                    .slot(
                        "amount",
                        t(format!(
                            "{} {}",
                            bilibi_locale::money(bill.amount, bill.minor_units),
                            bill.currency_code
                        )),
                    )
                    .slot("status", freight_badge(bill.status)?);
                if bill.status == FreightStatus::Draft {
                    row = row.slot(
                        "actions",
                        Html::render(&Button {
                            id: &format!("bill-submit-{}", bill.id),
                            button_type: "button",
                            event: "submit_bill",
                            name: "bill_id",
                            value: &bill.id.to_string(),
                            body: t("Submit"),
                            ..Button::default()
                        })
                        .unwrap_or(Html::EMPTY),
                    );
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.table_or_empty(
            "portal-bills",
            "Your freight bills",
            &[
                ("number", "Bill"),
                ("shipment", "Shipment"),
                ("amount", "Amount"),
                ("status", "Status"),
                ("actions", ""),
            ],
            rows,
            "No freight bills yet.",
        )?);
        let mut editors = Html::EMPTY;
        for bill in &self.bills {
            if !matches!(bill.status, FreightStatus::Draft | FreightStatus::Submitted) {
                continue;
            }
            let prefix = format!("bill-edit-{}", bill.id);
            let mut amount = bill.amount.normalize();
            amount.rescale(amount.scale().max(bill.minor_units));
            let mut fields = Html::EMPTY;
            fields.push(&render(
                &Field::named("bill_id")
                    .id(format!("{prefix}-id"))
                    .kind(InputKind::Hidden)
                    .value(bill.id.to_string()),
            )?);
            for (key, label, value) in [
                ("currency_code", "Currency", bill.currency_code.clone()),
                ("amount", "Amount", amount.to_string()),
                (
                    "reference",
                    "Reference",
                    bill.reference.clone().unwrap_or_default(),
                ),
                ("notes", "Notes", bill.notes.clone().unwrap_or_default()),
            ] {
                fields.push(&render(
                    &Field::named(key)
                        .id(format!("{prefix}-{key}"))
                        .label(label)
                        .value(value),
                )?);
            }
            let form = format!("{prefix}-form");
            let editor = render(&Form {
                id: form.as_str(),
                event: "update_bill",
                body: fields,
                actions: render(&Button {
                    id: &format!("{prefix}-save"),
                    button_type: "submit",
                    body: t("Save bill"),
                    ..Button::default()
                })?,
                ..Form::default()
            })?;
            editors.push(&editor);
        }
        if !editors.is_empty() {
            body.push(&render(&Card {
                id: "portal-bill-edit",
                body: editors,
                ..Card::default()
            })?);
        }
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
