//! Delivery breakdown in the existing purchase order list.
use crate::web::{format_date, format_qty, render};
use crate::OrderDelivery;
use bilibi_database::Result;
use bilibi_ui::{status_badge, BadgeKind, Fold, Html};

pub(super) fn cell(display: &bilibi_datetime::DisplayContext, row: &OrderDelivery) -> Result<Html> {
    let lines = row.order.outstanding_lines();
    let Some((first, _)) = lines.first() else {
        return Ok(Html::text("—"));
    };
    let date =
        |day: Option<&str>| day.map_or_else(|| "Unknown".into(), |iso| format_date(display, iso));
    let mut counts = Vec::new();
    if row.distinct_dates > 1 {
        counts.push(format!("{} dates", row.distinct_dates));
    }
    if row.missing_dates > 0 {
        counts.push(format!("{} undated", row.missing_dates));
    }
    if row.overdue_lines > 0 {
        counts.push(format!("{} late", row.overdue_lines));
    }
    let mut body = Html::EMPTY;
    for (line, due) in &lines {
        let remaining = format_qty(line.quantity - line.received_quantity);
        body.push(&render(&super::super::lists::TwoLineCell {
            first: &format!(
                "{} · Line {} · {}",
                date(*due),
                line.line_number,
                line.description
            ),
            second: Some(&format!("{remaining} {} remaining", line.unit)),
        })?);
    }
    let mut cell = render(&Fold {
        id: &format!("order-due-{}", row.order.id),
        title: &date(row.next_due.as_deref()),
        summary: &counts.join(" · "),
        open: false,
        body,
    })?;
    if row.overdue_lines > 0 {
        cell.push(&status_badge(BadgeKind::Danger, "Overdue"));
    }
    cell.push(&super::super::lists::second_line(&format!(
        "Line {} · {} · {} {}",
        first.line_number,
        first.description,
        format_qty(first.quantity - first.received_quantity),
        first.unit
    ))?);
    Ok(cell)
}
