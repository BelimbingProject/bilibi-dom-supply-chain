//! Shipment and receipt fulfillment modal state and table renderers for a transfer order.
use super::format_date;
use super::lists::{sort, Grid};
use crate::TransferOrder;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{params, Choice, EmptyState, Field, FlexRow, Html, InputKind};
use rust_decimal::Decimal;
use serde_json::Value;

#[derive(Clone, Default)]
pub(super) struct ShipLineInput {
    pub order_line_id: i64,
    pub lot_code: String,
    pub quantity: String,
}

#[derive(Clone)]
pub(super) struct ReceiveLineInput {
    pub shipment_line_id: i64,
    pub shipment_number: i32,
    pub item_ref: String,
    pub unit: String,
    pub lot_label: String,
    pub in_transit: String,
    pub quantity: String,
}

pub(super) struct ShipLineRow {
    pub index: usize,
    pub order_line: Field,
    pub remaining: String,
    pub lot_code: Field,
    pub quantity: Field,
}

pub(super) struct ReceiveLineRow {
    pub shipment_number: i32,
    pub item_ref: String,
    pub unit: String,
    pub lot_label: String,
    pub in_transit: String,
    pub quantity: Field,
}

#[derive(Default)]
pub(super) struct ShipState {
    pub open: bool,
    pub date: String,
    pub carrier: String,
    pub notes: String,
    pub lines: Vec<ShipLineInput>,
}

impl ShipState {
    pub(super) fn init(&mut self, o: &TransferOrder) {
        self.open = true;
        self.date.clear();
        self.carrier.clear();
        self.notes.clear();
        self.lines = o
            .lines
            .iter()
            .filter(|l| l.unshipped_quantity() > Decimal::ZERO)
            .map(|l| ShipLineInput {
                order_line_id: l.id,
                lot_code: String::new(),
                quantity: l.unshipped_quantity().to_string(),
            })
            .collect();
    }

    pub(super) fn read(&mut self, payload: &Value) -> Result<()> {
        let values = params::form_values_checked(payload, "ship", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        if let Some(v) = values.get("shipped_on") {
            self.date = v.clone();
        }
        if let Some(v) = values.get("carrier_reference") {
            self.carrier = v.clone();
        }
        if let Some(v) = values.get("notes") {
            self.notes = v.clone();
        }
        for (idx, line) in self.lines.iter_mut().enumerate() {
            let p = format!("line_{idx}_");
            if let Some(v) = values.get(&format!("{p}order_line_id")) {
                if let Ok(id) = v.parse::<i64>() {
                    line.order_line_id = id;
                }
            }
            if let Some(v) = values.get(&format!("{p}lot_code")) {
                line.lot_code = v.clone();
            }
            if let Some(v) = values.get(&format!("{p}quantity")) {
                line.quantity = v.clone();
            }
        }
        Ok(())
    }

    pub(super) fn controls(&self, o: &TransferOrder) -> (Field, Field, Field, Vec<ShipLineRow>) {
        let line_choices: Vec<Choice> = o
            .lines
            .iter()
            .filter(|l| l.unshipped_quantity() > Decimal::ZERO)
            .map(|l| {
                Choice::new(
                    format!("#{} · {} ({})", l.line_number, l.item_ref, l.unit),
                    l.id.to_string(),
                )
            })
            .collect();
        let ship_date = Field::in_form("ship", "shipped_on")
            .id("ship-date")
            .label("Ship date")
            .kind(InputKind::Date)
            .value(&self.date);
        let ship_carrier = Field::in_form("ship", "carrier_reference")
            .id("ship-carrier")
            .label("Carrier reference")
            .value(&self.carrier);
        let ship_notes = Field::in_form("ship", "notes")
            .id("ship-notes")
            .label("Notes")
            .kind(InputKind::Textarea)
            .attr("maxlength", "1000")
            .value(&self.notes);
        let rows = self
            .lines
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let rem = o
                    .lines
                    .iter()
                    .find(|l| l.id == row.order_line_id)
                    .map(|l| format!("{} {}", l.unshipped_quantity(), l.unit))
                    .unwrap_or_else(|| "—".into());
                ShipLineRow {
                    index: idx,
                    order_line: Field::in_form("ship", &format!("line_{idx}_order_line_id"))
                        .id(format!("ship-line-{idx}-order-line"))
                        .aria_label(format!("Shipment line {} order line", idx + 1))
                        .kind(InputKind::Select)
                        .options(line_choices.clone())
                        .value(row.order_line_id.to_string())
                        .wrapper_class("w-full"),
                    remaining: rem,
                    lot_code: Field::in_form("ship", &format!("line_{idx}_lot_code"))
                        .id(format!("ship-line-{idx}-lot"))
                        .aria_label(format!("Shipment line {} lot code", idx + 1))
                        .placeholder("Optional lot")
                        .value(&row.lot_code)
                        .wrapper_class("w-full"),
                    quantity: Field::in_form("ship", &format!("line_{idx}_quantity"))
                        .id(format!("ship-line-{idx}-qty"))
                        .aria_label(format!("Shipment line {} quantity", idx + 1))
                        .attr("inputmode", "decimal")
                        .value(&row.quantity)
                        .wrapper_class("w-28"),
                }
            })
            .collect();
        (ship_date, ship_carrier, ship_notes, rows)
    }
}

#[derive(Default)]
pub(super) struct ReceiveState {
    pub open: bool,
    pub date: String,
    pub notes: String,
    pub lines: Vec<ReceiveLineInput>,
}

impl ReceiveState {
    pub(super) fn init(&mut self, o: &TransferOrder) {
        self.open = true;
        self.date.clear();
        self.notes.clear();
        let mut rows = Vec::new();
        for s in &o.shipments {
            for sl in &s.lines {
                let rem = sl.in_transit_quantity();
                if rem > Decimal::ZERO {
                    rows.push(ReceiveLineInput {
                        shipment_line_id: sl.id,
                        shipment_number: s.shipment_number,
                        item_ref: sl.item_ref.clone(),
                        unit: sl.unit.clone(),
                        lot_label: sl.lot_code.clone().unwrap_or_else(|| "Unidentified".into()),
                        in_transit: rem.to_string(),
                        quantity: rem.to_string(),
                    });
                }
            }
        }
        self.lines = rows;
    }

    pub(super) fn read(&mut self, payload: &Value) -> Result<()> {
        let values = params::form_values_checked(payload, "receive", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        if let Some(v) = values.get("received_on") {
            self.date = v.clone();
        }
        if let Some(v) = values.get("notes") {
            self.notes = v.clone();
        }
        for (idx, line) in self.lines.iter_mut().enumerate() {
            if let Some(v) = values.get(&format!("line_{idx}_quantity")) {
                line.quantity = v.clone();
            }
        }
        Ok(())
    }

    pub(super) fn controls(&self) -> (Field, Field, Vec<ReceiveLineRow>) {
        let receive_date = Field::in_form("receive", "received_on")
            .id("receive-date")
            .label("Receive date")
            .kind(InputKind::Date)
            .value(&self.date);
        let receive_notes = Field::in_form("receive", "notes")
            .id("receive-notes")
            .label("Notes")
            .kind(InputKind::Textarea)
            .attr("maxlength", "1000")
            .value(&self.notes);
        let rows = self
            .lines
            .iter()
            .enumerate()
            .map(|(idx, row)| ReceiveLineRow {
                shipment_number: row.shipment_number,
                item_ref: row.item_ref.clone(),
                unit: row.unit.clone(),
                lot_label: row.lot_label.clone(),
                in_transit: row.in_transit.clone(),
                quantity: Field::in_form("receive", &format!("line_{idx}_quantity"))
                    .id(format!("receive-line-{idx}-qty"))
                    .aria_label(format!("Receive line {} quantity", idx + 1))
                    .attr("inputmode", "decimal")
                    .value(&row.quantity)
                    .wrapper_class("w-28"),
            })
            .collect();
        (receive_date, receive_notes, rows)
    }
}

pub(super) fn render_shipments_table(
    grid: &Grid,
    display: &DisplayContext,
    o: &TransferOrder,
) -> Result<Html> {
    let mut slines: Vec<_> = o
        .shipments
        .iter()
        .flat_map(|s| s.lines.iter().map(move |sl| (s, sl)))
        .collect();
    sort(&mut slines, &grid.list, |a, b, col| match col {
        "shipped_on" => a.0.shipped_on.cmp(&b.0.shipped_on),
        "order_line" => a.1.order_line_number.cmp(&b.1.order_line_number),
        "item" => a.1.item_ref.cmp(&b.1.item_ref),
        "lot" => a.1.lot_code.cmp(&b.1.lot_code),
        "shipped" => a.1.shipped_quantity.cmp(&b.1.shipped_quantity),
        "received" => a.1.received_quantity.cmp(&b.1.received_quantity),
        "in_transit" => a.1.in_transit_quantity().cmp(&b.1.in_transit_quantity()),
        "variance" => {
            a.1.transit_variance_quantity
                .cmp(&b.1.transit_variance_quantity)
        }
        "carrier" => a.0.carrier_reference.cmp(&b.0.carrier_reference),
        _ => {
            a.0.shipment_number
                .cmp(&b.0.shipment_number)
                .then(a.1.line_number.cmp(&b.1.line_number))
        }
    });
    let rows = slines
        .into_iter()
        .map(|(s, sl)| {
            Ok(FlexRow::new(sl.id.to_string())
                .slot(
                    "shipment",
                    Html::text(&format!("SHP-{}", s.shipment_number)),
                )
                .slot(
                    "shipped_on",
                    Html::text(&format_date(display, &s.shipped_on)),
                )
                .slot("order_line", Html::text(&sl.order_line_number.to_string()))
                .slot(
                    "item",
                    Html::text(&format!("{} ({})", sl.item_ref, sl.unit)),
                )
                .slot("lot", Html::text(sl.lot_code.as_deref().unwrap_or("—")))
                .slot("shipped", Html::text(&sl.shipped_quantity.to_string()))
                .slot("received", Html::text(&sl.received_quantity.to_string()))
                .slot(
                    "in_transit",
                    Html::text(&sl.in_transit_quantity().to_string()),
                )
                .slot(
                    "variance",
                    Html::text(&sl.transit_variance_quantity.to_string()),
                )
                .slot(
                    "carrier",
                    Html::text(s.carrier_reference.as_deref().unwrap_or("—")),
                ))
        })
        .collect::<Result<Vec<_>>>()?;
    grid.table(
        "Shipments",
        rows,
        EmptyState::missing(
            "No shipments yet",
            "Shipments moving stock into the in-transit location appear here.",
        ),
    )
}

pub(super) fn render_receipts_table(
    grid: &Grid,
    display: &DisplayContext,
    o: &TransferOrder,
) -> Result<Html> {
    let mut rlines: Vec<_> = o
        .receipts
        .iter()
        .flat_map(|r| r.lines.iter().map(move |rl| (r, rl)))
        .collect();
    sort(&mut rlines, &grid.list, |a, b, col| match col {
        "received_on" => a.0.received_on.cmp(&b.0.received_on),
        "shipment" => a.1.shipment_number.cmp(&b.1.shipment_number),
        "item" => a.1.item_ref.cmp(&b.1.item_ref),
        "lot" => a.1.lot_code.cmp(&b.1.lot_code),
        "received" => a.1.received_quantity.cmp(&b.1.received_quantity),
        _ => {
            a.0.receipt_number
                .cmp(&b.0.receipt_number)
                .then(a.1.line_number.cmp(&b.1.line_number))
        }
    });
    let rows = rlines
        .into_iter()
        .map(|(r, rl)| {
            Ok(FlexRow::new(rl.id.to_string())
                .slot("receipt", Html::text(&format!("RCV-{}", r.receipt_number)))
                .slot(
                    "received_on",
                    Html::text(&format_date(display, &r.received_on)),
                )
                .slot(
                    "shipment",
                    Html::text(&format!("SHP-{}", rl.shipment_number)),
                )
                .slot(
                    "item",
                    Html::text(&format!("{} ({})", rl.item_ref, rl.unit)),
                )
                .slot("lot", Html::text(rl.lot_code.as_deref().unwrap_or("—")))
                .slot("received", Html::text(&rl.received_quantity.to_string())))
        })
        .collect::<Result<Vec<_>>>()?;
    grid.table(
        "Receipts",
        rows,
        EmptyState::missing(
            "No receipts yet",
            "Receipts confirming arrival at the destination appear here.",
        ),
    )
}
