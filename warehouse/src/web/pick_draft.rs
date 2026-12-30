//! The line is fixed when the dialog opens. Only its lot rows can multiply.
use super::{render, text};
use crate::picking_types::PickCap;
use crate::{validate::positive_quantity, PickingList, PickingListLine};
use askama::Template;
use bilibi_database::{Error, Result};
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
    lots: Vec<Lot>,
    shortage: String,
    reason: String,
}

pub(super) struct PickDraft {
    revision: i32,
    groups: Vec<Group>,
    next_key: usize,
    focus: String,
}

#[derive(Template)]
#[template(path = "pick_draft.html")]
struct Dialog<'a> {
    flash: FlashMap<'a>,
    groups: Vec<GroupView<'a>>,
}

struct GroupView<'a> {
    line: &'a PickingListLine,
    can_pick: bool,
    lots: Vec<LotView>,
    balance: String,
    shortage: Field,
    reason: Field,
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
                Group {
                    line: line.clone(),
                    lots,
                    shortage: String::new(),
                    reason: String::new(),
                }
            })
            .collect();
        Self {
            revision: list.revision,
            next_key,
            groups,
            focus: String::new(),
        }
    }

    pub fn refresh(&mut self, list: &PickingList) {
        if list.revision != self.revision {
            return;
        }
        for group in &mut self.groups {
            let Some(line) = list.lines.iter().find(|l| l.id == group.line.id) else {
                continue;
            };
            group.line.pick_limit = line.pick_limit;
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
    }

    pub fn clear_focus(&mut self) {
        self.focus.clear();
    }

    pub fn event(&mut self, payload: &Value) -> Result<()> {
        self.focus.clear();
        let event = text(payload, "type");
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
                    lot.code.clone_from(v);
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
    fn scan_field(&self, field: Field) -> Result<Html> {
        let body = Form {
            id: &format!("{}-form", field.id),
            event: "pick_form",
            change: true,
            body: render(&field)?,
            ..Form::default()
        }
        .submit_event("next_pick_field")
        .map_err(|_| Error::Internal)?;
        render(&InlineSection {
            id: format!("{}-field", field.id),
            editing: self.focus == field.id,
            cancel_event: "close_pick".into(),
            body,
        })
    }

    pub fn dialog(&self, flash: FlashMap<'_>) -> Result<Html> {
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
            for lot in &group.lots {
                let key = lot.key;
                assigned += positive_quantity("quantity", &lot.quantity).unwrap_or_default();
                lots.push(LotView {
                    key,
                    code: self.scan_field(
                        field(format!("lot_{key}"), "Lot code", &lot.code).attr("maxlength", "255"),
                    )?,
                    quantity: self.scan_field(qty(
                        format!("qty_{key}"),
                        &format!("Picked quantity ({})", line.unit),
                        &lot.quantity,
                        !lot.code.trim().is_empty(),
                    ))?,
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
            let problem = if over_pick > Decimal::ZERO && unpickable > Decimal::ZERO {
                let lead = match cap {
                    Some(PickCap::AlreadyShipped(shipped)) if shipped >= unpickable => {
                        format!(
                            "Only {} {} unshipped to pick.",
                            bilibi_locale::quantity(pickable),
                            line.unit
                        )
                    }
                    Some(PickCap::SalesOrderCancelled) => "Sales order is cancelled.".into(),
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        "Sales order is no longer confirmed.".into()
                    }
                    _ => format!(
                        "Only {} {} available to pick.",
                        bilibi_locale::quantity(pickable),
                        line.unit
                    ),
                };
                if left < Decimal::ZERO && -left > over_pick {
                    Some(format!(
                        "{lead} Reduce picked quantities by {} {} and total quantities by {} {}.",
                        bilibi_locale::quantity(over_pick),
                        line.unit,
                        bilibi_locale::quantity(-left),
                        line.unit,
                    ))
                } else {
                    Some(format!(
                        "{lead} Reduce picked quantities by {} {}.",
                        bilibi_locale::quantity(over_pick),
                        line.unit,
                    ))
                }
            } else if left < Decimal::ZERO {
                Some(format!(
                    "Reduce the quantities by {} {}.",
                    bilibi_locale::quantity(-left),
                    line.unit
                ))
            } else {
                None
            };
            groups.push(GroupView {
                line,
                can_pick: pickable > Decimal::ZERO,
                lots,
                shortage,
                reason,
                balance: format!(
                    "{} {} to pick{cap_text}{assigned_text}{short_text} · {}",
                    bilibi_locale::quantity(pickable),
                    line.unit,
                    balance(left)
                ),
                problem,
            });
        }
        render(&Dialog { flash, groups })
    }
}
