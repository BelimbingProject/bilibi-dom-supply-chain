//! Transfer order detail page: details, lines, edit draft, ship, receive, cancel and short-close.
use super::lists::Grid;
use super::order_form::{
    build_header_fields, build_line_rows, read_draft_form, DraftLine, DraftLineRow,
};
use super::order_fulfill::{
    render_receipts_table, render_shipments_table, ReceiveLineRow, ReceiveState, ShipLineInput,
    ShipLineRow, ShipState,
};
use super::order_view::{
    render_actions, render_dialog, render_facts, render_history_table, render_lines_table, Action,
    PendingConfirm,
};
use super::{address, badge, capabilities, render, text, Core, Flash};
use crate::contributions::ORDERS_PATH;
use crate::{
    NewReceipt, NewReceiptLine, NewShipment, NewShipmentLine, NewTransferOrderLine, TransferOrder,
    TransferOrderChanges, MANAGE, RECEIVE, SHIP,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, EmptyState, Field, FlashMap, Html,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

const DENIED: &str = "You do not have permission to change transfer orders.";

#[derive(Template)]
#[template(path = "order.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    order: Option<&'a TransferOrder>,
    back: Html,
    status_line: Html,
    facts: Html,
    actions: Html,
    lines_table: Html,
    shipments_table: Html,
    receipts_table: Html,
    history_table: Html,
    editing: bool,
    edit_fields: Vec<Field>,
    edit_notes: Field,
    edit_lines: Vec<DraftLineRow>,
    shipping: bool,
    ship_date: Field,
    ship_carrier: Field,
    ship_notes: Field,
    ship_lines: Vec<ShipLineRow>,
    receiving: bool,
    receive_date: Field,
    receive_notes: Field,
    receive_lines: Vec<ReceiveLineRow>,
    dialog: Html,
    missing: Html,
}

#[derive(Template)]
#[template(path = "order_subtitle.html")]
struct Subtitle {
    badge: Html,
    route_summary: String,
}

pub(super) struct OrderPage {
    core: Arc<Core>,
    id: i64,
    order: Option<TransferOrder>,
    can_manage: bool,
    can_ship: bool,
    can_receive: bool,
    editing: bool,
    edit_form: HashMap<String, String>,
    edit_lines: Vec<DraftLine>,
    ship: ShipState,
    receive: ReceiveState,
    pending: Option<PendingConfirm>,
    flash: Flash,
    lines_grid: Grid,
    shipments_grid: Grid,
    receipts_grid: Grid,
    history_grid: Grid,
    display: DisplayContext,
    actors: HashMap<i64, String>,
}

impl OrderPage {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            order: None,
            can_manage: false,
            can_ship: false,
            can_receive: false,
            editing: false,
            edit_form: HashMap::new(),
            edit_lines: Vec::new(),
            ship: ShipState::default(),
            receive: ReceiveState::default(),
            pending: None,
            flash: Flash::default(),
            lines_grid: Grid::new(
                "order-lines-table",
                "lines_grid",
                "lines",
                &[
                    ("number", "#"),
                    ("item", "Item"),
                    ("description", "Description"),
                    ("unit", "Unit"),
                    ("ordered", "Ordered"),
                    ("shipped", "Shipped"),
                    ("received", "Received"),
                    ("in_transit", "In transit"),
                    ("variance", "Variance"),
                ],
                &["ordered", "shipped", "received", "in_transit", "variance"],
                query,
            )?,
            shipments_grid: Grid::new(
                "order-shipments-table",
                "shipments_grid",
                "shipments",
                &[
                    ("shipment", "Shipment"),
                    ("shipped_on", "Shipped on"),
                    ("order_line", "Order line"),
                    ("item", "Item"),
                    ("lot", "Lot"),
                    ("shipped", "Shipped"),
                    ("received", "Received"),
                    ("in_transit", "In transit"),
                    ("variance", "Variance"),
                    ("carrier", "Carrier ref"),
                ],
                &["shipped", "received", "in_transit", "variance"],
                query,
            )?,
            receipts_grid: Grid::new(
                "order-receipts-table",
                "receipts_grid",
                "receipts",
                &[
                    ("receipt", "Receipt"),
                    ("received_on", "Received on"),
                    ("shipment", "From shipment"),
                    ("item", "Item"),
                    ("lot", "Lot"),
                    ("received", "Received"),
                ],
                &["received"],
                query,
            )?,
            history_grid: Grid::new(
                "order-history-table",
                "history_grid",
                "history",
                &[
                    ("at", "When"),
                    ("status", "Status"),
                    ("from", "From"),
                    ("actor", "By"),
                    ("reason", "Reason"),
                ],
                &[],
                query,
            )?,
            display: DisplayContext::anonymous(),
            actors: HashMap::new(),
        })
    }

    pub(super) fn title(&self) -> String {
        self.order.as_ref().map_or("Transfer order".into(), |o| {
            format!("Transfer order #{}", o.transfer_number)
        })
    }

    async fn grants(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let grants = capabilities(db, scope).await?;
        self.can_manage = grants.contains(MANAGE);
        self.can_ship = grants.contains(SHIP);
        self.can_receive = grants.contains(RECEIVE);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &Db, scope: &Scope, rows_changed: bool) -> Result<()> {
        self.grants(db, scope).await?;
        let client = db.get().await?;
        let locale = self
            .core
            .locales
            .resolve(&**client, scope, None)
            .await?
            .locale;
        self.display = self
            .core
            .display
            .display(&**client, scope, None, locale)
            .await?;
        if !rows_changed {
            return Ok(());
        }
        self.order = match self
            .core
            .warehouse
            .get_transfer_order_in_tenant(db, scope, self.id)
            .await
        {
            Ok(o) => o,
            Err(Error::NotFound | Error::Forbidden) => None,
            Err(e) => return Err(e),
        };
        if let Some(o) = &self.order {
            let ids = o.events.iter().flat_map(|e| {
                [Some(e.actor_user_id), e.actor_impersonator_id]
                    .into_iter()
                    .flatten()
            });
            self.actors = self.core.resolve_users(db, scope, ids).await?;
            self.lines_grid.columns.load(&o.lines, |l| l.id.to_string());
            let slines: Vec<_> = o.shipments.iter().flat_map(|s| &s.lines).collect();
            self.shipments_grid
                .columns
                .load(&slines, |l| l.id.to_string());
            let rlines: Vec<_> = o.receipts.iter().flat_map(|r| &r.lines).collect();
            self.receipts_grid
                .columns
                .load(&rlines, |l| l.id.to_string());
            self.history_grid
                .columns
                .load(&o.events, |e| e.id.to_string());
        } else {
            self.actors.clear();
            self.pending = None;
            self.editing = false;
            self.ship.open = false;
            self.receive.open = false;
        }
        Ok(())
    }

    fn init_edit(&mut self, o: &TransferOrder) {
        self.editing = true;
        self.edit_form = HashMap::from([
            (
                "source_location_code".into(),
                o.source_location_code.clone(),
            ),
            (
                "destination_location_code".into(),
                o.destination_location_code.clone(),
            ),
            (
                "in_transit_location_code".into(),
                o.in_transit_location_code.clone().unwrap_or_default(),
            ),
            (
                "expected_ship_on".into(),
                o.expected_ship_on.clone().unwrap_or_default(),
            ),
            (
                "expected_receive_on".into(),
                o.expected_receive_on.clone().unwrap_or_default(),
            ),
            ("reference".into(), o.reference.clone().unwrap_or_default()),
            ("notes".into(), o.notes.clone().unwrap_or_default()),
        ]);
        self.edit_lines = o
            .lines
            .iter()
            .map(|l| DraftLine {
                item_ref: l.item_ref.clone(),
                description: l.description.clone().unwrap_or_default(),
                unit: l.unit.clone(),
                quantity: l.ordered_quantity.to_string(),
            })
            .collect();
    }

    async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        match text(payload, "type") {
            "lines_grid" => self.lines_grid.event(payload)?,
            "shipments_grid" => self.shipments_grid.event(payload)?,
            "receipts_grid" => self.receipts_grid.event(payload)?,
            "history_grid" => self.history_grid.event(payload)?,
            "clear-flash" => self.flash.clear(payload.get("key").and_then(Value::as_str)),
            "dismiss" => self.pending = None,
            "open_edit" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED);
                    return Ok(false);
                }
                if let Some(o) = self.order.clone() {
                    self.init_edit(&o);
                }
            }
            "close_edit" => self.editing = false,
            "edit_form" => read_draft_form(
                payload,
                "edit",
                &mut self.edit_form,
                &mut self.edit_lines,
                None,
                None,
            ),
            "add_edit_line" => {
                read_draft_form(
                    payload,
                    "edit",
                    &mut self.edit_form,
                    &mut self.edit_lines,
                    None,
                    None,
                );
                if self.edit_lines.len() < 50 {
                    self.edit_lines.push(DraftLine::default());
                }
            }
            "remove_edit_line" => {
                read_draft_form(
                    payload,
                    "edit",
                    &mut self.edit_form,
                    &mut self.edit_lines,
                    None,
                    None,
                );
                if self.edit_lines.len() > 1 {
                    if let Ok(idx) = text(payload, "value").parse::<usize>() {
                        if idx < self.edit_lines.len() {
                            self.edit_lines.remove(idx);
                        }
                    }
                }
            }
            "update_order" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED);
                    return Ok(true);
                }
                read_draft_form(
                    payload,
                    "edit",
                    &mut self.edit_form,
                    &mut self.edit_lines,
                    None,
                    None,
                );
                let Some(o) = &self.order else {
                    return Ok(true);
                };
                let get = |k: &str| self.edit_form.get(k).cloned().unwrap_or_default();
                let changes = TransferOrderChanges {
                    source_location_code: Some(get("source_location_code")),
                    destination_location_code: Some(get("destination_location_code")),
                    in_transit_location_code: Some(get("in_transit_location_code")),
                    expected_ship_on: Some(get("expected_ship_on")),
                    expected_receive_on: Some(get("expected_receive_on")),
                    reference: Some(get("reference")),
                    notes: Some(get("notes")),
                    lines: Some(
                        self.edit_lines
                            .iter()
                            .map(|l| NewTransferOrderLine {
                                item_ref: l.item_ref.clone(),
                                description: l.description.clone(),
                                unit: l.unit.clone(),
                                ordered_quantity: l.quantity.clone(),
                            })
                            .collect(),
                    ),
                };
                match super::calls::submit(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "update_order",
                    crate::agent::UPDATE,
                    super::calls::update(o.company_id, o.id, o.revision, &changes),
                )
                .await?
                {
                    Ok(_) => {
                        self.editing = false;
                        self.flash.success("Draft transfer order updated.");
                    }
                    Err(msg) => self.flash.error(msg),
                }
                return Ok(true);
            }
            "open_ship" => {
                self.grants(db, scope).await?;
                if !self.can_ship {
                    self.flash
                        .error("You do not have permission to ship transfer orders.");
                    return Ok(false);
                }
                if let Some(o) = self.order.clone() {
                    self.ship.init(&o);
                }
            }
            "close_ship" => self.ship.open = false,
            "ship_form" => self.ship.read(payload),
            "add_ship_line" => {
                self.ship.read(payload);
                if self.ship.lines.len() < 100 {
                    let default_id = self.ship.lines.last().map(|l| l.order_line_id).unwrap_or(0);
                    self.ship.lines.push(ShipLineInput {
                        order_line_id: default_id,
                        lot_code: String::new(),
                        quantity: String::new(),
                    });
                }
            }
            "remove_ship_line" => {
                self.ship.read(payload);
                if self.ship.lines.len() > 1 {
                    if let Ok(idx) = text(payload, "value").parse::<usize>() {
                        if idx < self.ship.lines.len() {
                            self.ship.lines.remove(idx);
                        }
                    }
                }
            }
            "save_shipment" => {
                self.grants(db, scope).await?;
                if !self.can_ship {
                    self.flash
                        .error("You do not have permission to ship transfer orders.");
                    return Ok(true);
                }
                self.ship.read(payload);
                let Some(o) = &self.order else {
                    return Ok(true);
                };
                let lines: Vec<NewShipmentLine> = self
                    .ship
                    .lines
                    .iter()
                    .filter(|l| !l.quantity.trim().is_empty())
                    .map(|l| NewShipmentLine {
                        transfer_order_line_id: l.order_line_id,
                        lot_code: l.lot_code.clone(),
                        quantity: l.quantity.clone(),
                    })
                    .collect();
                let input = NewShipment {
                    shipped_on: if self.ship.date.trim().is_empty() {
                        None
                    } else {
                        Some(self.ship.date.clone())
                    },
                    carrier_reference: self.ship.carrier.clone(),
                    notes: self.ship.notes.clone(),
                    lines,
                };
                match super::calls::submit(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "save_shipment",
                    crate::agent::SHIP_OP,
                    super::calls::ship(o.company_id, o.id, o.revision, &input),
                )
                .await?
                {
                    Ok(_) => {
                        self.ship.open = false;
                        self.flash.success("Shipment posted to in-transit.");
                    }
                    Err(msg) => self.flash.error(msg),
                }
                return Ok(true);
            }
            "open_receive" => {
                self.grants(db, scope).await?;
                if !self.can_receive {
                    self.flash
                        .error("You do not have permission to receive transfer orders.");
                    return Ok(false);
                }
                if let Some(o) = self.order.clone() {
                    self.receive.init(&o);
                }
            }
            "close_receive" => self.receive.open = false,
            "receive_form" => self.receive.read(payload),
            "save_receipt" => {
                self.grants(db, scope).await?;
                if !self.can_receive {
                    self.flash
                        .error("You do not have permission to receive transfer orders.");
                    return Ok(true);
                }
                self.receive.read(payload);
                let Some(o) = &self.order else {
                    return Ok(true);
                };
                let lines: Vec<NewReceiptLine> = self
                    .receive
                    .lines
                    .iter()
                    .filter(|l| {
                        let t = l.quantity.trim();
                        !t.is_empty() && t != "0"
                    })
                    .map(|l| NewReceiptLine {
                        shipment_line_id: l.shipment_line_id,
                        quantity: l.quantity.clone(),
                    })
                    .collect();
                let input = NewReceipt {
                    received_on: if self.receive.date.trim().is_empty() {
                        None
                    } else {
                        Some(self.receive.date.clone())
                    },
                    notes: self.receive.notes.clone(),
                    lines,
                };
                match super::calls::submit(
                    db,
                    &self.core,
                    scope,
                    credential,
                    "save_receipt",
                    crate::agent::RECEIVE_OP,
                    super::calls::receive(o.company_id, o.id, o.revision, &input),
                )
                .await?
                {
                    Ok(_) => {
                        self.receive.open = false;
                        self.flash.success("Goods received at destination.");
                    }
                    Err(msg) => self.flash.error(msg),
                }
                return Ok(true);
            }
            kind @ ("transition" | "confirm") => {
                self.grants(db, scope).await?;
                let action = if kind == "transition" {
                    Action::parse(text(payload, "action"))
                } else {
                    self.pending.as_ref().map(|p| p.action)
                };
                if !self.can_manage && (kind == "transition" || action.is_some()) {
                    self.flash.error(DENIED);
                    return Ok(true);
                }
                if let Some(action) = action {
                    if kind == "transition" {
                        let Some(o) = &self.order else {
                            return Ok(true);
                        };
                        self.pending = Some(PendingConfirm {
                            action,
                            reason: text(payload, "reason").chars().take(500).collect(),
                            revision: o.revision,
                        });
                    } else if let Some(pending) = self.pending.take() {
                        let Some(o) = &self.order else {
                            return Ok(true);
                        };
                        let contract = match pending.action {
                            Action::Cancel => crate::agent::CANCEL,
                            Action::Close => crate::agent::CLOSE,
                        };
                        match super::calls::submit(
                            db,
                            &self.core,
                            scope,
                            credential,
                            "confirm",
                            contract,
                            super::calls::reason_action(
                                o.company_id,
                                o.id,
                                pending.revision,
                                &pending.reason,
                            ),
                        )
                        .await?
                        {
                            Ok(_) => {
                                let msg = match pending.action {
                                    Action::Cancel => "Draft transfer order cancelled.",
                                    Action::Close => "Transfer order closed.",
                                };
                                self.flash.success(msg);
                            }
                            Err(msg) => self.flash.error(msg),
                        }
                    }
                }
                return Ok(true);
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }

    pub(super) fn render(&self) -> Result<String> {
        let mut view = View {
            flash: self.flash.map(),
            order: self.order.as_ref(),
            back: render(&BackLink {
                href: ORDERS_PATH,
                title: "Back to transfer orders",
                ..BackLink::default()
            })?,
            status_line: Html::EMPTY,
            facts: Html::EMPTY,
            actions: Html::EMPTY,
            lines_table: Html::EMPTY,
            shipments_table: Html::EMPTY,
            receipts_table: Html::EMPTY,
            history_table: Html::EMPTY,
            editing: self.editing,
            edit_fields: Vec::new(),
            edit_notes: Field::default(),
            edit_lines: Vec::new(),
            shipping: self.ship.open,
            ship_date: Field::default(),
            ship_carrier: Field::default(),
            ship_notes: Field::default(),
            ship_lines: Vec::new(),
            receiving: self.receive.open,
            receive_date: Field::default(),
            receive_notes: Field::default(),
            receive_lines: Vec::new(),
            dialog: Html::EMPTY,
            missing: render(
                &EmptyState::missing(
                    "This transfer order is not available.",
                    "It may belong to another company, or the link is out of date.",
                )
                .id("transfer-order-missing")
                .action(render(&Button {
                    href: ORDERS_PATH,
                    body: Html::text("Back to transfer orders"),
                    ..Button::default()
                })?),
            )?,
        };
        let Some(o) = &self.order else {
            return view.render().map_err(|_| Error::Internal);
        };
        let via = o.in_transit_location_code.as_deref().unwrap_or("default");
        view.status_line = render(&Subtitle {
            badge: badge(o.status)?,
            route_summary: format!(
                "{} -> {} -> {}",
                o.source_location_code, via, o.destination_location_code
            ),
        })?;
        view.facts = render_facts(&self.display, o)?;
        view.actions = render_actions(o, self.can_manage, self.can_ship, self.can_receive)?;
        view.dialog = render_dialog(o, self.pending.as_ref())?;
        view.lines_table = render_lines_table(&self.lines_grid, o)?;
        view.shipments_table = render_shipments_table(&self.shipments_grid, &self.display, o)?;
        view.receipts_table = render_receipts_table(&self.receipts_grid, &self.display, o)?;
        view.history_table =
            render_history_table(&self.history_grid, &self.display, o, &self.actors)?;

        if self.editing {
            let (fields, notes) = build_header_fields("edit", "edit", &self.edit_form);
            view.edit_fields = fields;
            view.edit_notes = notes;
            view.edit_lines = build_line_rows("edit", "edit", &self.edit_lines);
        }
        if self.ship.open {
            let (date, carrier, notes, rows) = self.ship.controls(o);
            view.ship_date = date;
            view.ship_carrier = carrier;
            view.ship_notes = notes;
            view.ship_lines = rows;
        }
        if self.receive.open {
            let (date, notes, rows) = self.receive.controls();
            view.receive_date = date;
            view.receive_notes = notes;
            view.receive_lines = rows;
        }

        view.render().map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for OrderPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.lines_grid.params(values)?;
                    self.shipments_grid.params(values)?;
                    self.receipts_grid.params(values)?;
                    self.history_grid.params(values)?;
                    rows_changed = false;
                }
                LiveInput::Event(payload) => {
                    rows_changed = self
                        .event(request.db, request.scope, request.credential, payload)
                        .await?;
                }
            }
            self.load(request.db, request.scope, rows_changed).await?;
            let html = self.render()?;
            let mut query = self.lines_grid.list.to_params();
            query.extend(self.shipments_grid.list.to_params());
            query.extend(self.receipts_grid.list.to_params());
            query.extend(self.history_grid.list.to_params());
            Ok(LiveBody {
                html,
                query,
                path: Some(address(self.id)),
                rows: self.order.as_ref().map_or(0, |o| o.lines.len()),
                ..LiveBody::default()
            })
        })
    }
}
