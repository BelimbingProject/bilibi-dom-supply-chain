//! The line is fixed when the dialog opens. Only its lot rows can multiply.
use super::picking_choices::{code_control, decode_custom_code, CodeControlSpec, LotChoiceCatalog};
use super::{render, text};
use crate::picking_records::quantity_unit;
use crate::picking_types::PickCap;
use crate::{validate::positive_quantity, PickingList, PickingListLine};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision};
use bilibi_ui::{params, Field, FlashMap, Form, Html, InlineSection};
use rust_decimal::Decimal;
use serde_json::{json, Value};

#[derive(Default)]
struct Lot {
    key: usize,
    code: String,
    quantity: String,
}

struct Group {
    line: PickingListLine,
    revision: i32,
    opened_pickable: Decimal,
    opened_outstanding: Decimal,
    lots: Vec<Lot>,
    shortage: String,
    reason: String,
}

impl Group {
    fn changed(&self, latest_revision: i32) -> bool {
        self.line.remaining_quantity() < self.opened_pickable
            || self.line.outstanding() < self.opened_outstanding
            || self.revision != latest_revision
    }
}

pub(super) struct PickDraft {
    revision: i32,
    latest_revision: i32,
    groups: Vec<Group>,
    next_key: usize,
    focus: String,
    reset_notice: Option<String>,
}

#[derive(Template)]
#[template(path = "pick_draft.html")]
struct Dialog<'a> {
    flash: FlashMap<'a>,
    reset_notice: Option<&'a str>,
    groups: Vec<GroupView<'a>>,
}

struct ShipmentLink {
    label: String,
    href: Option<String>,
    when: Option<String>,
}

struct StaleNotice {
    summary: String,
    shipments: Vec<ShipmentLink>,
    reset_hint: &'static str,
    reset_label: &'static str,
}

struct GroupView<'a> {
    line: &'a PickingListLine,
    can_pick: bool,
    lots: Vec<LotView>,
    balance: String,
    shortage: Field,
    reason: Field,
    stale: Option<StaleNotice>,
    problem: Option<String>,
}

struct LotView {
    key: usize,
    code: Html,
    quantity: Html,
}

pub(super) fn balance(left: Decimal) -> String {
    if left < Decimal::ZERO {
        format!("{} over", bilibi_locale::quantity(-left))
    } else {
        format!("{} left", bilibi_locale::quantity(left))
    }
}

pub(super) fn quantity_error(raw: &str) -> Option<String> {
    positive_quantity("quantity", raw)
        .err()
        .map(|e| format!("Quantity {}.", e.message))
}

impl PickDraft {
    pub fn new(list: &PickingList) -> Self {
        let mut next_key = 0;
        let groups: Vec<_> = list
            .lines
            .iter()
            .filter(|l| l.outstanding() > Decimal::ZERO)
            .map(|line| {
                let lots = if line.remaining_quantity() > Decimal::ZERO {
                    let key = next_key;
                    next_key += 1;
                    vec![Lot {
                        key,
                        ..Lot::default()
                    }]
                } else {
                    Vec::new()
                };
                let opened_pickable = line.remaining_quantity();
                let opened_outstanding = line.outstanding();
                Group {
                    line: line.clone(),
                    revision: list.revision,
                    opened_pickable,
                    opened_outstanding,
                    lots,
                    shortage: String::new(),
                    reason: String::new(),
                }
            })
            .collect();
        Self {
            revision: list.revision,
            latest_revision: list.revision,
            next_key,
            groups,
            focus: String::new(),
            reset_notice: None,
        }
    }

    pub fn refresh(&mut self, list: &PickingList) -> bool {
        if self
            .groups
            .iter()
            .any(|group| !list.lines.iter().any(|l| l.id == group.line.id))
        {
            return false;
        }
        self.latest_revision = list.revision;
        for group in &mut self.groups {
            let Some(line) = list.lines.iter().find(|l| l.id == group.line.id) else {
                return false;
            };
            group.line = line.clone();
            if group.line.remaining_quantity() > Decimal::ZERO {
                if group.lots.is_empty() {
                    group.lots.push(Lot {
                        key: self.next_key,
                        ..Lot::default()
                    });
                    self.next_key += 1;
                }
            } else if group
                .lots
                .iter()
                .all(|l| l.code.trim().is_empty() && l.quantity.trim().is_empty())
            {
                group.lots.clear();
            }
        }
        true
    }

    pub fn reset_stale(&mut self, line_id: i64) -> Option<String> {
        let latest = self.latest_revision;
        let next_key = &mut self.next_key;
        let group = self.groups.iter_mut().find(|g| g.line.id == line_id)?;
        let pickable = group.line.remaining_quantity();
        let outstanding = group.line.outstanding();
        group.lots.clear();
        if pickable > Decimal::ZERO {
            group.lots.push(Lot {
                key: *next_key,
                ..Lot::default()
            });
            *next_key += 1;
        }
        group.opened_pickable = pickable;
        group.opened_outstanding = outstanding;
        group.revision = latest;
        let kept_short = positive_quantity("quantity", &group.shortage).ok();
        let msg = if let Some(qty) = kept_short {
            format!(
                "Stock changed. Pick entries on line {} were cleared and the shortage of {} was kept. Review before confirming.",
                group.line.line_number,
                quantity_unit(qty, &group.line.unit),
            )
        } else {
            format!(
                "Stock changed. Pick entries on line {} were cleared. Review before confirming.",
                group.line.line_number
            )
        };
        if self.groups.iter().all(|g| !g.changed(latest)) {
            self.revision = latest;
        }
        self.reset_notice = Some(msg.clone());
        Some(msg)
    }

    pub fn dismiss_notice(&mut self) {
        self.reset_notice = None;
    }

    pub fn clear_focus(&mut self) {
        self.focus.clear();
    }

    pub fn event(&mut self, payload: &Value) -> Result<()> {
        self.focus.clear();
        let event = text(payload, "type");
        if event != "dismiss_pick_notice" {
            self.reset_notice = None;
        }
        let target = text(payload, "key");
        let fields = params::form_values_checked(payload, "pick", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        for group in &mut self.groups {
            let id = group.line.id;
            let can_pick = group.line.remaining_quantity() > Decimal::ZERO;
            if let Some(v) = fields.get(&format!("short_{id}")) {
                group.shortage.clone_from(v);
            }
            if let Some(v) = fields.get(&format!("reason_{id}")) {
                group.reason.clone_from(v);
            }
            if event == "remove_pick_row" && group.lots.len() > 1 {
                group.lots.retain(|lot| target != lot.key.to_string());
            }
            let mut add = can_pick && event == "add_pick_row" && target == id.to_string();
            for lot in &mut group.lots {
                let code = format!("lot_{}", lot.key);
                let qty = format!("qty_{}", lot.key);
                if let Some(v) = fields.get(&code) {
                    lot.code = decode_custom_code(v);
                    if event == "next_pick_field" {
                        self.focus.clone_from(&qty);
                    }
                }
                if let Some(v) = fields.get(&qty) {
                    lot.quantity.clone_from(v);
                    if can_pick && event == "next_pick_field" && quantity_error(v).is_none() {
                        add = true;
                    }
                }
            }
            if add {
                self.focus = format!("lot_{}", self.next_key);
                group.lots.push(Lot {
                    key: self.next_key,
                    ..Lot::default()
                });
                self.next_key += 1;
            }
        }
        Ok(())
    }

    pub fn payload(&self, list: &PickingList) -> Value {
        let mut allocations = Vec::new();
        let mut short_picks = Vec::new();
        for group in &self.groups {
            let id = group.line.id;
            for lot in &group.lots {
                // A lot without a quantity must reach validation too.
                if !lot.code.trim().is_empty() || !lot.quantity.trim().is_empty() {
                    allocations.push(json!({"picking_list_line_id": id, "lot_code": lot.code, "quantity": lot.quantity}));
                }
            }
            if !group.shortage.trim().is_empty() || !group.reason.trim().is_empty() {
                short_picks.push(json!({"picking_list_line_id": id, "short_quantity": group.shortage, "reason": group.reason}));
            }
        }
        json!({"company_id": list.company_id, "id": list.id, "expected_revision": self.revision,
               "allocations": allocations, "short_picks": short_picks})
    }

    // Each field posts on its own so a scanner's Enter can only advance,
    // never confirm. InlineSection focuses the newly active field.
    fn scan_field(&self, field_id: &str, control: Html) -> Result<Html> {
        let body = Form {
            id: &format!("{field_id}-form"),
            event: "pick_form",
            change: true,
            body: control,
            ..Form::default()
        }
        .submit_event("next_pick_field")
        .map_err(|_| Error::Internal)?;
        render(&InlineSection {
            id: format!("{field_id}-field"),
            editing: self.focus == field_id,
            cancel_event: "close_pick".into(),
            body,
        })
    }

    pub fn dialog(
        &self,
        flash: FlashMap<'_>,
        display: &DisplayContext,
        can_view_sales: bool,
        lot_catalog: &LotChoiceCatalog,
    ) -> Result<Html> {
        let mut groups = Vec::new();
        for group in &self.groups {
            let line = &group.line;
            let field = |key: String, label: &str, value: &str| {
                Field::in_form("pick", &key)
                    .id(&key)
                    .label(label)
                    .value(value)
                    .attr("data-debounce", "180")
                    .wrapper_class("mb-0")
            };
            let qty = |key, label: &str, raw: &str, required: bool| {
                let mut f = field(key, label, raw).attr("inputmode", "decimal");
                if required || !raw.trim().is_empty() {
                    if let Some(msg) = quantity_error(raw) {
                        f.errors.push(msg);
                    }
                }
                f
            };
            let mut assigned = Decimal::ZERO;
            let mut lots = Vec::new();
            let line_lots = lot_catalog.for_line(line);
            for lot in &group.lots {
                let key = lot.key;
                let lot_id = format!("lot_{key}");
                let qty_id = format!("qty_{key}");
                assigned += positive_quantity("quantity", &lot.quantity).unwrap_or_default();
                let lot_html = code_control(CodeControlSpec {
                    id: &lot_id,
                    form: "pick",
                    name: &lot_id,
                    label: "Lot code",
                    value: &lot.code,
                    allow_custom: true,
                    custom_label: "Use lot",
                    wrapper_class: "mb-0",
                    debounce: Some("180"),
                    options: &line_lots,
                    ..Default::default()
                })?;
                let qty_field = qty(
                    qty_id.clone(),
                    &format!("Picked quantity ({})", line.unit),
                    &lot.quantity,
                    !lot.code.trim().is_empty(),
                );
                lots.push(LotView {
                    key,
                    code: self.scan_field(&lot_id, lot_html)?,
                    quantity: self.scan_field(&qty_id, render(&qty_field)?)?,
                });
            }
            let short = positive_quantity("quantity", &group.shortage).unwrap_or_default();
            let pickable = line.remaining_quantity();
            let outstanding = line.outstanding();
            let unpickable = (outstanding - pickable).max(Decimal::ZERO);
            let cap = if unpickable > Decimal::ZERO {
                line.pick_cap()
            } else {
                None
            };
            let left = outstanding - assigned - short;
            let over_pick = assigned - pickable;
            let mut shortage = qty(
                format!("short_{}", line.id),
                &format!("Short quantity ({})", line.unit),
                &group.shortage,
                !group.reason.trim().is_empty(),
            );
            let mut reason = field(format!("reason_{}", line.id), "Short reason", &group.reason)
                .attr("maxlength", "500");
            if unpickable > Decimal::ZERO {
                shortage = shortage.placeholder(unpickable.normalize().to_string());
                match cap {
                    Some(PickCap::AlreadyShipped(shipped)) if shipped >= unpickable => {
                        reason = reason.placeholder("Already shipped");
                    }
                    Some(PickCap::SalesOrderCancelled) => {
                        reason = reason.placeholder("Sales order cancelled");
                    }
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        reason = reason.placeholder("Sales order no longer confirmed");
                    }
                    _ => {}
                }
            }
            if short > Decimal::ZERO && group.reason.trim().is_empty() {
                reason.errors.push("Give a reason for the shortage.".into());
            }
            let cap_text = if unpickable.is_zero() {
                String::new()
            } else {
                match cap {
                    Some(PickCap::AlreadyShipped(shipped)) if shipped >= unpickable => {
                        format!(" · {} already shipped", bilibi_locale::quantity(unpickable))
                    }
                    Some(PickCap::AlreadyShipped(shipped)) => {
                        format!(
                            " · {} already shipped · {} unavailable",
                            bilibi_locale::quantity(shipped),
                            bilibi_locale::quantity(unpickable - shipped)
                        )
                    }
                    Some(PickCap::SalesOrderCancelled) => " · sales order cancelled".into(),
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        " · sales order no longer confirmed".into()
                    }
                    _ => format!(" · {} unavailable", bilibi_locale::quantity(unpickable)),
                }
            };
            let assigned_text = if pickable > Decimal::ZERO || !lots.is_empty() {
                format!(" · {} assigned", bilibi_locale::quantity(assigned))
            } else {
                String::new()
            };
            let short_text = if short.is_zero() {
                String::new()
            } else {
                format!(" · {} short", bilibi_locale::quantity(short))
            };
            let balance_changed = group.changed(self.latest_revision);
            let stale = if balance_changed {
                let summary = match cap {
                    Some(PickCap::AlreadyShipped(shipped)) if pickable > Decimal::ZERO => format!(
                        "Balance changed while this form was open: {} already shipped. Only {} can still be picked (down from {}).",
                        quantity_unit(shipped, &line.unit),
                        quantity_unit(pickable, &line.unit),
                        quantity_unit(group.opened_pickable, &line.unit),
                    ),
                    Some(PickCap::AlreadyShipped(shipped)) => format!(
                        "Balance changed while this form was open: {} already shipped. Nothing remains to pick on this line.",
                        quantity_unit(shipped, &line.unit),
                    ),
                    Some(PickCap::SalesOrderCancelled) => {
                        "Balance changed while this form was open: sales order was cancelled. Nothing remains to pick on this line.".into()
                    }
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        "Balance changed while this form was open: sales order is no longer confirmed. Nothing remains to pick on this line.".into()
                    }
                    _ if pickable < group.opened_pickable => format!(
                        "Balance changed while this form was open: pickable quantity dropped from {} to {}.",
                        quantity_unit(group.opened_pickable, &line.unit),
                        quantity_unit(pickable, &line.unit),
                    ),
                    _ if outstanding < group.opened_outstanding => format!(
                        "Balance changed while this form was open: remaining quantity changed from {} to {}.",
                        quantity_unit(group.opened_outstanding, &line.unit),
                        quantity_unit(outstanding, &line.unit),
                    ),
                    _ => "This picking list changed while this form was open. Review the live balance before confirming.".into(),
                };
                let shipments = line
                    .shipped_provenance()
                    .iter()
                    .map(|prov| {
                        let num = prov
                            .delivery_number
                            .as_deref()
                            .map(|n| {
                                if n.starts_with('#') {
                                    format!("Delivery {n}")
                                } else {
                                    format!("Delivery #{n}")
                                }
                            })
                            .or_else(|| prov.delivery_id.map(|id| format!("Delivery #{id}")))
                            .unwrap_or_else(|| "Delivery".into());
                        let label = format!("{num} ({})", quantity_unit(prov.quantity, &line.unit));
                        let href = can_view_sales
                            .then_some(prov.delivery_id)
                            .flatten()
                            .map(|id| format!("/commerce/delivery-orders/{id}"));
                        let when = prov
                            .shipped_at
                            .as_deref()
                            .and_then(|raw| raw.parse::<jiff::Timestamp>().ok())
                            .map(|ts| display.render(ts, Format::DateTime, Precision::Minute).text);
                        ShipmentLink { label, href, when }
                    })
                    .collect();
                let has_short = !group.shortage.trim().is_empty();
                Some(StaleNotice {
                    summary,
                    shipments,
                    reset_hint: if has_short {
                        "Clear the old pick entries and keep the entered shortage to review before confirming."
                    } else {
                        "Clear the old pick entries to review against the current balance before confirming."
                    },
                    reset_label: if has_short {
                        "Keep shortage and clear pick"
                    } else {
                        "Clear pick entries"
                    },
                })
            } else {
                None
            };
            let problem = if over_pick > Decimal::ZERO && unpickable > Decimal::ZERO {
                let lead = match cap {
                    Some(PickCap::AlreadyShipped(shipped)) if shipped >= unpickable => {
                        format!(
                            "Only {} unshipped to pick.",
                            quantity_unit(pickable, &line.unit),
                        )
                    }
                    Some(PickCap::SalesOrderCancelled) => "Sales order is cancelled.".into(),
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        "Sales order is no longer confirmed.".into()
                    }
                    _ => format!(
                        "Only {} available to pick.",
                        quantity_unit(pickable, &line.unit),
                    ),
                };
                if left < Decimal::ZERO && -left > over_pick {
                    Some(format!(
                        "{lead} Reduce picked quantities by {} and total quantities by {}.",
                        quantity_unit(over_pick, &line.unit),
                        quantity_unit(-left, &line.unit),
                    ))
                } else {
                    Some(format!(
                        "{lead} Reduce picked quantities by {}.",
                        quantity_unit(over_pick, &line.unit),
                    ))
                }
            } else if left < Decimal::ZERO {
                Some(format!(
                    "Reduce the quantities by {}.",
                    quantity_unit(-left, &line.unit),
                ))
            } else {
                None
            };
            let balance_line = if balance_changed && over_pick > Decimal::ZERO {
                let was = if pickable < group.opened_pickable {
                    format!(" (was {})", bilibi_locale::quantity(group.opened_pickable))
                } else {
                    String::new()
                };
                format!(
                    "{} to pick{was}{cap_text} · {} entered before change{short_text}",
                    quantity_unit(pickable, &line.unit),
                    bilibi_locale::quantity(assigned),
                )
            } else {
                format!(
                    "{} to pick{cap_text}{assigned_text}{short_text} · {}",
                    quantity_unit(pickable, &line.unit),
                    balance(left)
                )
            };
            groups.push(GroupView {
                line,
                can_pick: pickable > Decimal::ZERO,
                lots,
                shortage,
                reason,
                stale,
                balance: balance_line,
                problem,
            });
        }
        render(&Dialog {
            flash,
            reset_notice: self.reset_notice.as_deref(),
            groups,
        })
    }
}
