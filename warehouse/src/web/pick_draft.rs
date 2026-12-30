//! The line is fixed when the dialog opens. Only its lot rows can multiply.
use super::{format_qty, render, text};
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
        format!("{} over", format_qty(-left))
    } else {
        format!("{} left", format_qty(left))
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

    fn view<'a>(&'a self, flash: FlashMap<'a>) -> Result<Dialog<'a>> {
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
                        format!(" · {} already shipped", format_qty(unpickable))
                    }
                    Some(PickCap::AlreadyShipped(shipped)) => {
                        format!(
                            " · {} already shipped · {} unavailable",
                            format_qty(shipped),
                            format_qty(unpickable - shipped)
                        )
                    }
                    Some(PickCap::SalesOrderCancelled) => " · sales order cancelled".into(),
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        " · sales order no longer confirmed".into()
                    }
                    _ => format!(" · {} unavailable", format_qty(unpickable)),
                }
            };
            let assigned_text = if pickable > Decimal::ZERO || !lots.is_empty() {
                format!(" · {} assigned", format_qty(assigned))
            } else {
                String::new()
            };
            let short_text = if short.is_zero() {
                String::new()
            } else {
                format!(" · {} short", format_qty(short))
            };
            let problem = if over_pick > Decimal::ZERO && unpickable > Decimal::ZERO {
                let lead = match cap {
                    Some(PickCap::AlreadyShipped(shipped)) if shipped >= unpickable => {
                        format!(
                            "Only {} {} unshipped to pick.",
                            format_qty(pickable),
                            line.unit
                        )
                    }
                    Some(PickCap::SalesOrderCancelled) => "Sales order is cancelled.".into(),
                    Some(PickCap::SalesOrderNotConfirmed) => {
                        "Sales order is no longer confirmed.".into()
                    }
                    _ => format!(
                        "Only {} {} available to pick.",
                        format_qty(pickable),
                        line.unit
                    ),
                };
                if left < Decimal::ZERO && -left > over_pick {
                    Some(format!(
                        "{lead} Reduce picked quantities by {} {} and total quantities by {} {}.",
                        format_qty(over_pick),
                        line.unit,
                        format_qty(-left),
                        line.unit,
                    ))
                } else {
                    Some(format!(
                        "{lead} Reduce picked quantities by {} {}.",
                        format_qty(over_pick),
                        line.unit,
                    ))
                }
            } else if left < Decimal::ZERO {
                Some(format!(
                    "Reduce the quantities by {} {}.",
                    format_qty(-left),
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
                    format_qty(pickable),
                    line.unit,
                    balance(left)
                ),
                problem,
            });
        }
        Ok(Dialog { flash, groups })
    }

    pub fn dialog(&self, flash: FlashMap<'_>) -> Result<Html> {
        render(&self.view(flash)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sales_balance::limit_pick;
    use crate::{
        ConfirmPickInput, ConfirmedSalesOrder, ConfirmedSalesOrderLine, NewPickAllocation,
        PickingStatus, Refusal, ShortPickInput,
    };
    use bilibi_ui::NO_FLASH;
    use std::time::SystemTime;

    fn sample_order(
        status: &str,
        ordered: i64,
        allocated: i64,
        shipped: i64,
    ) -> ConfirmedSalesOrder {
        ConfirmedSalesOrder {
            id: 1,
            company_id: 1,
            sales_order_id: 20,
            sales_order_number: "SO-20".into(),
            sales_order_revision: 1,
            status: status.into(),
            customer_kind: None,
            customer_id: None,
            customer_code: None,
            part_count: 1,
            parts_received: 1,
            confirmed_at: SystemTime::UNIX_EPOCH,
            cancelled_at: None,
            lines: vec![ConfirmedSalesOrderLine {
                id: 1,
                line_number: 1,
                product_id: None,
                item_ref: "BRACKET".into(),
                description: Some("Brackets".into()),
                unit: "pcs".into(),
                ordered_quantity: Decimal::from(ordered),
                allocated_quantity: Decimal::from(allocated),
                shipped_elsewhere: Decimal::from(shipped),
            }],
        }
    }

    fn sample_list(
        requested: i64,
        picked: i64,
        order: Option<&ConfirmedSalesOrder>,
    ) -> PickingList {
        let mut list = PickingList {
            id: 10,
            company_id: 1,
            picking_number: 1,
            status: PickingStatus::InProgress,
            warehouse_location_code: "EAST".into(),
            sales_order_id: Some(20),
            sales_order_number: Some("SO-20".into()),
            customer_kind: None,
            customer_id: None,
            customer_code: None,
            reference: None,
            notes: None,
            cancel_reason: None,
            created_by_user_id: 1,
            created_by_impersonator_id: None,
            picked_at: None,
            packed_at: None,
            cancelled_by_user_id: None,
            cancelled_by_impersonator_id: None,
            cancelled_at: None,
            revision: 2,
            created_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            lines: vec![PickingListLine {
                id: 101,
                line_number: 1,
                source_order_line_number: Some(1),
                product_id: None,
                item_ref: "BRACKET".into(),
                description: Some("Brackets".into()),
                unit: "pcs".into(),
                bin_code: Some("A-12".into()),
                pick_sequence: 1,
                requested_quantity: Decimal::from(requested),
                picked_quantity: Decimal::from(picked),
                short_quantity: Decimal::ZERO,
                short_reason: None,
                pick_limit: None,
            }],
            allocations: Vec::new(),
            events: Vec::new(),
        };
        if let Some(order) = order {
            limit_pick(&mut list, order);
        }
        list
    }

    #[test]
    fn fully_shipped_line_stays_open_for_short_close() {
        let order = sample_order("confirmed", 10, 10, 7);
        let list = sample_list(10, 3, Some(&order));
        let mut draft = PickDraft::new(&list);
        let initial = draft.view(NO_FLASH).unwrap();
        assert_eq!(initial.groups.len(), 1);
        assert!(!initial.groups[0].can_pick);
        assert!(initial.groups[0].lots.is_empty());
        assert_eq!(
            initial.groups[0].balance,
            "0 pcs to pick · 7 already shipped · 7 left"
        );
        assert!(initial.groups[0].problem.is_none());
        let html = initial.render().unwrap();
        assert!(html.contains("Already shipped"));
        assert!(!html.contains("add-pick-row-101"));

        draft
            .event(&json!({"type": "add_pick_row", "key": "101"}))
            .unwrap();
        assert!(draft.view(NO_FLASH).unwrap().groups[0].lots.is_empty());

        draft
            .event(&json!({
                "type": "pick_form",
                "pick[short_101]": "7",
                "pick[reason_101]": "Already shipped"
            }))
            .unwrap();
        let closed = draft.view(NO_FLASH).unwrap();
        assert_eq!(
            closed.groups[0].balance,
            "0 pcs to pick · 7 already shipped · 7 short · 0 left"
        );
        assert!(closed.groups[0].problem.is_none());
        let payload = draft.payload(&list);
        assert_eq!(payload["allocations"], json!([]));
        assert_eq!(
            payload["short_picks"],
            json!([{"picking_list_line_id": 101, "short_quantity": "7", "reason": "Already shipped"}])
        );
        assert!(crate::picking_validate::confirm_pick(
            &list,
            &ConfirmPickInput {
                allocations: Vec::new(),
                short_picks: vec![ShortPickInput {
                    picking_list_line_id: 101,
                    short_quantity: "7".into(),
                    reason: "Already shipped".into(),
                }],
            },
        )
        .is_ok());

        draft
            .event(&json!({"type": "pick_form", "pick[short_101]": "8"}))
            .unwrap();
        assert_eq!(
            draft.view(NO_FLASH).unwrap().groups[0].problem.as_deref(),
            Some("Reduce the quantities by 1 pcs.")
        );
    }

    #[test]
    fn partly_shipped_line_separates_pickable_limit_from_outstanding_total() {
        let order = sample_order("confirmed", 10, 10, 5);
        let list = sample_list(10, 2, Some(&order));
        let mut draft = PickDraft::new(&list);
        let initial = draft.view(NO_FLASH).unwrap();
        assert!(initial.groups[0].can_pick);
        assert_eq!(initial.groups[0].lots.len(), 1);
        assert_eq!(
            initial.groups[0].balance,
            "3 pcs to pick · 5 already shipped · 0 assigned · 8 left"
        );

        draft
            .event(&json!({
                "type": "pick_form",
                "pick[qty_0]": "3",
                "pick[short_101]": "5",
                "pick[reason_101]": "Already shipped"
            }))
            .unwrap();
        let balanced = draft.view(NO_FLASH).unwrap();
        assert_eq!(
            balanced.groups[0].balance,
            "3 pcs to pick · 5 already shipped · 3 assigned · 5 short · 0 left"
        );
        assert!(balanced.groups[0].problem.is_none());

        draft
            .event(&json!({
                "type": "pick_form",
                "pick[qty_0]": "4",
                "pick[short_101]": ""
            }))
            .unwrap();
        assert_eq!(
            draft.view(NO_FLASH).unwrap().groups[0].problem.as_deref(),
            Some("Only 3 pcs unshipped to pick. Reduce picked quantities by 1 pcs.")
        );
        assert!(matches!(
            crate::picking_validate::confirm_pick(
                &list,
                &ConfirmPickInput {
                    allocations: vec![NewPickAllocation {
                        picking_list_line_id: 101,
                        lot_code: String::new(),
                        quantity: "4".into(),
                    }],
                    short_picks: Vec::new(),
                },
            ),
            Err(Refusal::OverPicked {
                line_number: 1,
                remaining
            }) if remaining == Decimal::from(3)
        ));

        draft
            .event(&json!({
                "type": "pick_form",
                "pick[qty_0]": "4",
                "pick[short_101]": "6"
            }))
            .unwrap();
        assert_eq!(
            draft.view(NO_FLASH).unwrap().groups[0].problem.as_deref(),
            Some("Only 3 pcs unshipped to pick. Reduce picked quantities by 1 pcs and total quantities by 2 pcs.")
        );

        draft
            .event(&json!({
                "type": "pick_form",
                "pick[qty_0]": "3",
                "pick[short_101]": "6"
            }))
            .unwrap();
        assert_eq!(
            draft.view(NO_FLASH).unwrap().groups[0].problem.as_deref(),
            Some("Reduce the quantities by 1 pcs.")
        );
    }

    #[test]
    fn refresh_updates_pickable_without_hiding_typed_lots_or_updating_stale_revision() {
        let initial_order = sample_order("confirmed", 10, 10, 3);
        let mut list = sample_list(10, 2, Some(&initial_order));
        let mut draft = PickDraft::new(&list);
        draft
            .event(&json!({"type": "pick_form", "pick[qty_0]": "4"}))
            .unwrap();

        let shipped_order = sample_order("confirmed", 10, 10, 8);
        limit_pick(&mut list, &shipped_order);
        draft.refresh(&list);
        let view = draft.view(NO_FLASH).unwrap();
        assert!(!view.groups[0].can_pick);
        assert_eq!(view.groups[0].lots.len(), 1);
        assert_eq!(
            view.groups[0].problem.as_deref(),
            Some("Only 0 pcs unshipped to pick. Reduce picked quantities by 4 pcs.")
        );

        draft
            .event(&json!({"type": "pick_form", "pick[qty_0]": ""}))
            .unwrap();
        draft.refresh(&list);
        assert!(draft.view(NO_FLASH).unwrap().groups[0].lots.is_empty());

        list.revision = 3;
        limit_pick(&mut list, &initial_order);
        draft.refresh(&list);
        assert!(draft.view(NO_FLASH).unwrap().groups[0].lots.is_empty());
        assert_eq!(draft.payload(&list)["expected_revision"], json!(2));
    }

    #[test]
    fn cancelled_order_states_cancellation_instead_of_shipped() {
        let cancelled = sample_order("cancelled", 10, 10, 0);
        let list = sample_list(10, 0, Some(&cancelled));
        let mut draft = PickDraft::new(&list);
        let initial = draft.view(NO_FLASH).unwrap();
        assert!(!initial.groups[0].can_pick);
        assert!(initial.groups[0].lots.is_empty());
        assert_eq!(
            initial.groups[0].balance,
            "0 pcs to pick · sales order cancelled · 10 left"
        );
        assert!(initial.groups[0].problem.is_none());
        let html = initial.render().unwrap();
        assert!(html.contains("Sales order cancelled"));
        assert!(!html.contains("Already shipped"));
        assert!(!html.contains("already shipped"));

        draft
            .event(&json!({
                "type": "pick_form",
                "pick[short_101]": "10",
                "pick[reason_101]": "Sales order cancelled"
            }))
            .unwrap();
        let closed = draft.view(NO_FLASH).unwrap();
        assert_eq!(
            closed.groups[0].balance,
            "0 pcs to pick · sales order cancelled · 10 short · 0 left"
        );
        assert!(closed.groups[0].problem.is_none());
        assert!(crate::picking_validate::confirm_pick(
            &list,
            &ConfirmPickInput {
                allocations: Vec::new(),
                short_picks: vec![ShortPickInput {
                    picking_list_line_id: 101,
                    short_quantity: "10".into(),
                    reason: "Sales order cancelled".into(),
                }],
            },
        )
        .is_ok());

        let confirmed = sample_order("confirmed", 10, 10, 0);
        let mut live_list = sample_list(10, 0, Some(&confirmed));
        let mut live_draft = PickDraft::new(&live_list);
        live_draft
            .event(&json!({"type": "pick_form", "pick[qty_0]": "4"}))
            .unwrap();
        limit_pick(&mut live_list, &cancelled);
        live_draft.refresh(&live_list);
        let refreshed = live_draft.view(NO_FLASH).unwrap();
        assert_eq!(
            refreshed.groups[0].balance,
            "0 pcs to pick · sales order cancelled · 4 assigned · 6 left"
        );
        assert_eq!(
            refreshed.groups[0].problem.as_deref(),
            Some("Sales order is cancelled. Reduce picked quantities by 4 pcs.")
        );

        live_draft
            .event(&json!({"type": "pick_form", "pick[short_101]": "12"}))
            .unwrap();
        assert_eq!(
            live_draft.view(NO_FLASH).unwrap().groups[0]
                .problem
                .as_deref(),
            Some("Sales order is cancelled. Reduce picked quantities by 4 pcs and total quantities by 6 pcs.")
        );
    }

    #[test]
    fn unconfirmed_and_unshipped_caps_never_claim_already_shipped() {
        let closed_order = sample_order("closed", 10, 10, 0);
        let mut list = sample_list(10, 0, Some(&sample_order("confirmed", 10, 10, 0)));
        let mut draft = PickDraft::new(&list);
        draft
            .event(&json!({"type": "pick_form", "pick[qty_0]": "4"}))
            .unwrap();
        limit_pick(&mut list, &closed_order);
        draft.refresh(&list);
        let view = draft.view(NO_FLASH).unwrap();
        assert_eq!(
            view.groups[0].balance,
            "0 pcs to pick · sales order no longer confirmed · 4 assigned · 6 left"
        );
        assert_eq!(
            view.groups[0].problem.as_deref(),
            Some("Sales order is no longer confirmed. Reduce picked quantities by 4 pcs.")
        );
        let html = view.render().unwrap();
        assert!(html.contains("Sales order no longer confirmed"));
        assert!(!html.contains("Already shipped"));
        assert!(!html.contains("already shipped"));

        let over_allocated = sample_order("confirmed", 10, 12, 0);
        let over_list = sample_list(10, 0, Some(&over_allocated));
        let mut over_draft = PickDraft::new(&over_list);
        let over_view = over_draft.view(NO_FLASH).unwrap();
        assert_eq!(
            over_view.groups[0].balance,
            "8 pcs to pick · 2 unavailable · 0 assigned · 10 left"
        );
        let over_html = over_view.render().unwrap();
        assert!(!over_html.contains("Already shipped"));
        assert!(!over_html.contains("already shipped"));
        over_draft
            .event(&json!({"type": "pick_form", "pick[qty_0]": "9"}))
            .unwrap();
        assert_eq!(
            over_draft.view(NO_FLASH).unwrap().groups[0]
                .problem
                .as_deref(),
            Some("Only 8 pcs available to pick. Reduce picked quantities by 1 pcs.")
        );
    }
}
