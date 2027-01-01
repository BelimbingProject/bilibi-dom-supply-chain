//! Short-pick summary and follow-up block shown at the top of a picking list
//! detail page whenever any line has a recorded shortage.
use super::{actor_label, render};
use crate::picking_contributions::PICKING_LISTS_PATH;
use crate::picking_records::{event_records_short_pick, quantity_unit};
use crate::{ConfirmedSalesOrder, PickingList, PickingStatus};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{params, Badge, BadgeKind, Button, Html};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};

#[derive(Template)]
#[template(path = "short_pick_summary.html")]
struct ShortPickSummary {
    totals: String,
    recorded_by: Option<String>,
    lines: Vec<ShortLineView>,
    follow_up_text: String,
    follow_up_action: Html,
    activity_hint: String,
}

struct ShortLineView {
    item: String,
    short_qty: String,
    reason: String,
}

pub(super) fn short_summary_badge(list: &PickingList) -> Result<Option<Html>> {
    if list.status == PickingStatus::Cancelled {
        return Ok(None);
    }
    let mut shorts = BTreeMap::<&str, Decimal>::new();
    for line in &list.lines {
        if line.short_quantity > Decimal::ZERO {
            *shorts.entry(line.unit.as_str()).or_default() += line.short_quantity;
        }
    }
    if shorts.is_empty() {
        return Ok(None);
    }
    let text = if shorts.len() == 1 {
        let (unit, qty) = shorts.into_iter().next().unwrap();
        format!("{} short", quantity_unit(qty, unit))
    } else {
        "Short pick".to_owned()
    };
    Ok(Some(render(&Badge::status(BadgeKind::Warning, &text))?))
}

pub(super) fn render_short_pick_summary(
    list: &PickingList,
    order: Option<&ConfirmedSalesOrder>,
    users: &HashMap<i64, String>,
) -> Result<Html> {
    if list.status == PickingStatus::Cancelled {
        return Ok(Html::EMPTY);
    }
    let short_lines: Vec<_> = list
        .lines
        .iter()
        .filter(|l| l.short_quantity > Decimal::ZERO)
        .collect();
    if short_lines.is_empty() {
        return Ok(Html::EMPTY);
    }

    let mut by_unit = BTreeMap::<&str, (Decimal, Decimal, Decimal)>::new();
    for line in &list.lines {
        let entry = by_unit.entry(line.unit.as_str()).or_default();
        entry.0 += line.picked_quantity;
        entry.1 += line.short_quantity;
        entry.2 += line.remaining_quantity();
    }
    let totals = by_unit
        .into_iter()
        .map(|(unit, (picked, short, left))| {
            let mut seg = format!(
                "{} picked · {} short",
                quantity_unit(picked, unit),
                quantity_unit(short, unit),
            );
            if left > Decimal::ZERO {
                seg.push_str(&format!(" · {} left", quantity_unit(left, unit)));
            }
            seg
        })
        .collect::<Vec<_>>()
        .join(" · ");

    let mut actors = Vec::new();
    for event in list.events.iter().filter(|e| {
        matches!(
            e.to_status,
            PickingStatus::InProgress | PickingStatus::Picked
        ) && event_records_short_pick(e.reason.as_deref())
    }) {
        let label = actor_label(users, event.actor_user_id, event.actor_impersonator_id);
        if !actors.contains(&label) {
            actors.push(label);
        }
    }
    let recorded_by = (!actors.is_empty()).then(|| actors.join(", "));

    let lines = short_lines
        .into_iter()
        .map(|l| {
            let item = match l.description.as_deref().map(str::trim) {
                Some(desc) if !desc.is_empty() && desc != l.item_ref.trim() => {
                    format!("{} — {desc}", l.item_ref)
                }
                _ => l.item_ref.clone(),
            };
            ShortLineView {
                item,
                short_qty: quantity_unit(l.short_quantity, &l.unit),
                reason: l
                    .short_reason
                    .clone()
                    .unwrap_or_else(|| "No reason recorded".into()),
            }
        })
        .collect();

    let orders_href = |so_num: &str| {
        params::address(
            PICKING_LISTS_PATH,
            &HashMap::from([
                ("company".to_owned(), list.company_id.to_string()),
                ("tab".to_owned(), "orders".to_owned()),
                ("search".to_owned(), so_num.to_owned()),
            ]),
        )
    };
    let (follow_up_text, follow_up_action, activity_hint) =
        match (list.sales_order_number.as_deref(), order) {
            (Some(so_num), Some(so)) if so.status == "confirmed" => {
                let so_label =
                    if so_num.starts_with('#') || !so_num.chars().all(|c| c.is_ascii_digit()) {
                        so_num.to_owned()
                    } else {
                        format!("#{so_num}")
                    };
                let mut open = BTreeMap::<&str, Decimal>::new();
                for line in &so.lines {
                    let qty = line.open_quantity();
                    if qty > Decimal::ZERO {
                        *open.entry(line.unit.as_str()).or_default() += qty;
                    }
                }
                if open.is_empty() {
                    (
                        format!("No open balance remains on sales order {so_label}."),
                        Html::EMPTY,
                        "Add a follow-up task in Activities below if a check is still needed."
                            .into(),
                    )
                } else {
                    let open_summary = open
                        .into_iter()
                        .map(|(unit, qty)| quantity_unit(qty, unit))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let href = orders_href(so_num);
                    let button = render(&Button {
                        id: "short-pick-open-balance",
                        href: &href,
                        body: Html::text("Pick open balance"),
                        ..Button::default()
                    })?;
                    (
                        format!("Open balance on sales order {so_label}: {open_summary}."),
                        button,
                        "Assign a follow-up task in Activities below if restock is needed.".into(),
                    )
                }
            }
            (Some(so_num), Some(so)) if so.status == "cancelled" => {
                let so_label =
                    if so_num.starts_with('#') || !so_num.chars().all(|c| c.is_ascii_digit()) {
                        so_num.to_owned()
                    } else {
                        format!("#{so_num}")
                    };
                (
                    format!("Sales order {so_label} is cancelled."),
                    Html::EMPTY,
                    String::new(),
                )
            }
            (Some(so_num), _) => {
                let so_label =
                    if so_num.starts_with('#') || !so_num.chars().all(|c| c.is_ascii_digit()) {
                        so_num.to_owned()
                    } else {
                        format!("#{so_num}")
                    };
                let href = orders_href(so_num);
                let button = render(&Button {
                    id: "short-pick-open-balance",
                    href: &href,
                    body: Html::text("Check sales order"),
                    ..Button::default()
                })?;
                (
                    format!("Short pick recorded against sales order {so_label}."),
                    button,
                    "Assign a follow-up task in Activities below if restock is needed.".into(),
                )
            }
            (None, _) => (
                "Short quantity closed on this picking list.".into(),
                Html::EMPTY,
                "Assign a follow-up task in Activities below to track restock.".into(),
            ),
        };

    render(&ShortPickSummary {
        totals,
        recorded_by,
        lines,
        follow_up_text,
        follow_up_action,
        activity_hint,
    })
}
