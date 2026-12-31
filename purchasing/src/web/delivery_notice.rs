//! One delivery notice at `/supply-chain/delivery-notices/{id}`: who sends
//! what against which order, how much of each item has arrived, and the
//! button that starts a receipt against it. Purchasing staff accept or reject
//! it and assign a forwarder here; the receiving team opens it with the
//! receive capability alone and sees no freight bill.
//!
//! Every write-shaped event checks its capability again in the company that
//! owns the notice, and the facade checks once more inside the write.
use super::delivery_detail::{
    assign_form, bill_cards, decision, dialog, progress, PendingRejection, Rejection,
};
use super::{capabilities_in, render, text, Core, Flash};
use crate::contributions::DELIVERIES_PATH;
use crate::{
    DeliveryDocumentKind, DeliveryNotice, DeliveryStatus, Forwarder, OrderStatus, Outcome,
    APPROVE_ORDERS, MANAGE_ORDERS, VIEW,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, BuiltinColumn, Button, ButtonVariant, EmptyState, Fact, Facts, FlashMap,
    FlexRow, FlexTable, Html, ListColumns, RecordLink,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

/// Receiving's capabilities, by name: this module may not depend on it.
const RECEIVING_VIEW: &str = "supply-chain.receiving.view";
const RECEIVING_MANAGE_RECEIPTS: &str = "supply-chain.receiving.receipts.manage";

#[derive(Template)]
#[template(path = "delivery_notice.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    notice: Option<&'a DeliveryNotice>,
    header_actions: Html,
    facts: Html,
    lines: Html,
    documents: Html,
    decision: Html,
    assign: Html,
    bills: Vec<Html>,
    dialog: Html,
    missing: Html,
}

pub(super) struct NoticePage {
    core: Arc<Core>,
    id: i64,
    notice: Option<DeliveryNotice>,
    forwarders: Vec<Forwarder>,
    can_view: bool,
    can_approve: bool,
    can_manage: bool,
    can_receive: bool,
    /// The order still takes a receipt.
    receivable: bool,
    assign_error: Option<String>,
    pending: Option<PendingRejection>,
    flash: Flash,
}

impl NoticePage {
    pub(super) fn new(core: Arc<Core>, path: &HashMap<String, String>) -> Self {
        Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            notice: None,
            forwarders: Vec::new(),
            can_view: false,
            can_approve: false,
            can_manage: false,
            can_receive: false,
            receivable: false,
            assign_error: None,
            pending: None,
            flash: Flash::default(),
        }
    }

    pub(super) fn title(&self) -> String {
        match &self.notice {
            Some(notice) => format!("Delivery notice #{}", notice.notice_number),
            None => "Delivery notice".into(),
        }
    }

    async fn grant(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let grants = match &self.notice {
            Some(notice) => capabilities_in(db, scope, notice.company_id).await?,
            None => Default::default(),
        };
        self.can_view = grants.contains(VIEW);
        self.can_approve = self.can_view && grants.contains(APPROVE_ORDERS);
        self.can_manage = self.can_view && grants.contains(MANAGE_ORDERS);
        self.can_receive =
            grants.contains(RECEIVING_VIEW) && grants.contains(RECEIVING_MANAGE_RECEIPTS);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let core = self.core.clone();
        let purchasing = &core.purchasing;
        self.notice = match purchasing
            .delivery_notice_in_tenant(db, scope, self.id)
            .await
        {
            Ok(notice) => notice,
            Err(Error::NotFound | Error::Forbidden) => None,
            Err(error) => return Err(error),
        };
        self.grant(db, scope).await?;
        self.forwarders.clear();
        self.receivable = false;
        let Some(notice) = &self.notice else {
            return Ok(());
        };
        if self.can_manage {
            self.forwarders = super::or_empty(
                purchasing
                    .list_forwarders(db, scope, notice.company_id, false)
                    .await,
            )?;
        }
        if notice.status.awaits_goods() {
            self.receivable = match purchasing.receipt_source(db, scope, notice.order_id).await {
                Ok(Some(order)) => {
                    !order.opening
                        && matches!(
                            order.status,
                            OrderStatus::Sent | OrderStatus::PartiallyReceived
                        )
                }
                Ok(None) | Err(Error::NotFound | Error::Forbidden) => false,
                Err(error) => return Err(error),
            };
        }
        Ok(())
    }

    async fn event(&mut self, db: &mut Db, scope: &Scope, payload: &Value) -> Result<()> {
        let kind = text(payload, "type");
        match kind {
            "clear-flash" => {
                self.flash.clear(payload.get("key").and_then(Value::as_str));
                return Ok(());
            }
            "notice_lines_grid" => return Ok(()),
            "dismiss_decision" => {
                self.pending = None;
                return Ok(());
            }
            "accept_notice" | "reject_notice" | "assign_forwarder" | "accept_bill"
            | "reject_bill" | "confirm_decision" => {}
            _ => return Err(Error::Invalid),
        }
        self.grant(db, scope).await?;
        let allowed = if kind == "assign_forwarder" {
            self.can_manage
        } else {
            self.can_approve
        };
        let Some(notice) = self.notice.as_ref().filter(|_| allowed) else {
            self.pending = None;
            self.flash.forbidden("change delivery notices");
            return Ok(());
        };
        let (company, id) = (notice.company_id, notice.id);
        // A bill is decided here only when it is one of this notice's.
        let bill = text(payload, "bill_id")
            .parse::<i64>()
            .ok()
            .filter(|bill| notice.bills.iter().any(|shown| shown.id == *bill));
        let core = self.core.clone();
        let purchasing = &core.purchasing;
        match kind {
            "accept_notice" => {
                let outcome = purchasing
                    .decide_delivery_notice(db, scope, company, id, true, None)
                    .await?;
                self.report(outcome, "Delivery notice accepted.");
            }
            "assign_forwarder" => {
                self.assign_error = None;
                let Some(forwarder) = text(payload, "forwarder_id").parse::<i64>().ok() else {
                    self.assign_error = Some("Choose a forwarder.".into());
                    self.flash.error("Choose a forwarder first.");
                    return Ok(());
                };
                let outcome = purchasing
                    .assign_forwarder(db, scope, company, id, forwarder)
                    .await?;
                self.report(outcome, "Forwarder assigned.");
            }
            "accept_bill" => {
                let Some(bill) = bill else {
                    self.flash
                        .error("That freight bill is no longer available.");
                    return Ok(());
                };
                let outcome = purchasing
                    .decide_freight_bill(db, scope, company, bill, true, None)
                    .await?;
                self.report(outcome, "Freight bill accepted.");
            }
            "reject_notice" | "reject_bill" => {
                let reason = text(payload, "reason").trim().to_owned();
                if reason.is_empty() {
                    self.flash.error("Enter a reason before rejecting.");
                    return Ok(());
                }
                let target = if kind == "reject_notice" {
                    Some(Rejection::Notice(id))
                } else {
                    bill.map(Rejection::Bill)
                };
                let Some(target) = target else {
                    self.flash
                        .error("That freight bill is no longer available.");
                    return Ok(());
                };
                self.pending = Some(PendingRejection { target, reason });
            }
            _ => match self.pending.take() {
                Some(PendingRejection {
                    target: Rejection::Notice(_),
                    reason,
                }) => {
                    let outcome = purchasing
                        .decide_delivery_notice(db, scope, company, id, false, Some(&reason))
                        .await?;
                    self.report(outcome, "Delivery notice rejected.");
                }
                Some(PendingRejection {
                    target: Rejection::Bill(bill),
                    reason,
                }) => {
                    let outcome = purchasing
                        .decide_freight_bill(db, scope, company, bill, false, Some(&reason))
                        .await?;
                    self.report(outcome, "Freight bill rejected.");
                }
                None => {}
            },
        }
        Ok(())
    }

    fn report<T>(&mut self, outcome: Outcome<T>, saved: &str) {
        match outcome {
            Outcome::Saved(_) => self.flash.success(saved),
            Outcome::Refused(refusal) => self.flash.error(refusal.text()),
            Outcome::CompanyArchived => self.flash.error("This company is archived and read-only."),
        }
    }

    fn facts(&self, notice: &DeliveryNotice) -> Result<Html> {
        let display = bilibi_datetime::DisplayContext::anonymous();
        let order = format!("Purchase order #{}", notice.order_number);
        let order_href = format!("/supply-chain/purchase-orders/{}", notice.order_id);
        let mut items = vec![
            Fact {
                title: "Supplier",
                id: "notice-supplier",
                value: Html::text(&format!(
                    "{} ({})",
                    notice.supplier_name, notice.supplier_code
                )),
            },
            Fact {
                title: "Order",
                id: "notice-order",
                value: if self.can_view {
                    render(&RecordLink {
                        workspace: false,
                        kind: crate::MODULE,
                        record_id: &notice.order_id.to_string(),
                        href: &order_href,
                        class: "text-link hover:underline",
                        body: Html::text(&order),
                    })?
                } else {
                    Html::text(&order)
                },
            },
            Fact {
                title: "Delivery order number",
                id: "notice-reference",
                value: Html::text(notice.reference.as_deref().unwrap_or("—")),
            },
            Fact {
                title: "Status",
                id: "notice-status",
                value: super::portal::delivery_badge(notice.status)?,
            },
            Fact {
                title: "Expected",
                id: "notice-expected",
                value: Html::text(
                    &notice
                        .expected_on
                        .as_deref()
                        .map_or("—".into(), |d| super::format_date(&display, d)),
                ),
            },
            Fact {
                title: "Forwarder",
                id: "notice-forwarder",
                value: Html::text(
                    notice
                        .forwarder_name
                        .as_deref()
                        .or(notice.forwarder_code.as_deref())
                        .unwrap_or("Not assigned"),
                ),
            },
        ];
        if let Some(notes) = &notice.notes {
            items.push(Fact {
                title: "Note",
                id: "notice-notes",
                value: Html::text(notes),
            });
        }
        if let Some(reason) = notice
            .decision_reason
            .as_deref()
            .filter(|_| notice.status == DeliveryStatus::Rejected)
        {
            items.push(Fact {
                title: "Rejected because",
                id: "notice-reason",
                value: Html::text(reason),
            });
        }
        render(&Facts {
            id: "notice-facts",
            items,
        })
    }

    fn lines(&self, notice: &DeliveryNotice) -> Result<Html> {
        // no table: the lines of the one notice already open on this page
        let columns = ListColumns::mount(
            "notice-lines-table",
            vec![
                BuiltinColumn::new("item", "Item"),
                BuiltinColumn::new("progress", "Arrived"),
                BuiltinColumn::new("line", "Order line"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows = notice
            .lines
            .iter()
            .map(|line| {
                let item = match &line.item_ref {
                    Some(item) => format!("{item} · {}", line.description),
                    None => line.description.clone(),
                };
                Ok(FlexRow::new(line.id.to_string())
                    .slot("item", Html::text(&item))
                    .slot(
                        "progress",
                        progress(line, &format!("notice-line-progress-{}", line.id))?,
                    )
                    .slot("line", Html::text(&line.line_number.to_string())))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = FlexTable::new("notice-lines-table", columns.flex_columns(), rows)
            .phone_columns(&["item", "progress", "line"]);
        table.event = "notice_lines_grid";
        table.caption = "Items on this notice";
        table.framed = false;
        render(&table)
    }

    fn documents(&self, notice: &DeliveryNotice) -> Result<Html> {
        let mut items = Vec::new();
        for kind in DeliveryDocumentKind::ALL {
            let value = match notice.documents.get(&kind) {
                // Base Media serves a paper to purchasing view, and to the
                // receiving team while the notice awaits goods or is received.
                Some(id) if self.can_view || notice.papers_for_receiving() => {
                    super::delivery_documents::download_link(
                        kind,
                        &format!("/media/attachments/{id}"),
                    )?
                }
                Some(_) => Html::text("Attached"),
                None if kind == DeliveryDocumentKind::DeliveryNote
                    && notice.status.awaits_goods() =>
                {
                    Html::text(
                        "Not attached yet. The supplier can add it until every item on this notice has arrived.",
                    )
                }
                None => Html::text("None"),
            };
            items.push(Fact {
                title: kind.label(),
                id: kind.as_str(),
                value,
            });
        }
        render(&Facts {
            id: "notice-documents-facts",
            items,
        })
    }

    pub(super) fn render(&self) -> Result<String> {
        let mut header_actions = Html::EMPTY;
        let Some(notice) = &self.notice else {
            let mut missing = EmptyState::missing(
                "This delivery notice is not available.",
                "It may belong to another company, or the link is out of date.",
            )
            .id("notice-missing");
            if self.can_view {
                missing = missing.action(render(&Button {
                    href: DELIVERIES_PATH,
                    body: Html::text("Back to delivery notices"),
                    ..Button::default()
                })?);
            }
            return View {
                flash: self.flash.map(),
                notice: None,
                header_actions,
                facts: Html::EMPTY,
                lines: Html::EMPTY,
                documents: Html::EMPTY,
                decision: Html::EMPTY,
                assign: Html::EMPTY,
                bills: Vec::new(),
                dialog: Html::EMPTY,
                missing: render(&missing)?,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        if self.can_receive && self.receivable {
            header_actions.push(&render(&Button {
                id: "notice-receive",
                href: &format!(
                    "/supply-chain/receive?order={}&notice={}",
                    notice.order_id, notice.id
                ),
                variant: ButtonVariant::Primary,
                body: Html::text("Receive"),
                ..Button::default()
            })?);
        }
        if self.can_view {
            header_actions.push(&render(&BackLink {
                href: DELIVERIES_PATH,
                title: "Back to delivery notices",
                ..BackLink::default()
            })?);
        }
        let mut decide = Html::EMPTY;
        if self.can_approve && notice.status == DeliveryStatus::Submitted {
            let (accept, reject) = decision(notice)?;
            decide.push(&accept);
            decide.push(&reject);
        }
        let assignable = match notice.status {
            DeliveryStatus::Cancelled | DeliveryStatus::Rejected => false,
            DeliveryStatus::Received => notice.forwarder_id.is_none(),
            _ => true,
        };
        let assign = if self.can_manage && assignable {
            assign_form(notice, &self.forwarders, self.assign_error.as_deref())?
        } else {
            Html::EMPTY
        };
        View {
            flash: self.flash.map(),
            notice: Some(notice),
            header_actions,
            facts: self.facts(notice)?,
            lines: self.lines(notice)?,
            documents: self.documents(notice)?,
            decision: decide,
            assign,
            bills: bill_cards(notice, self.can_approve)?,
            dialog: dialog(self.pending.as_ref())?,
            missing: Html::EMPTY,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for NoticePage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(payload) = request.input {
                self.event(request.db, request.scope, payload).await?;
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                ..LiveBody::default()
            })
        })
    }
}
