//! Delivery breakdown in the existing purchase order list.
use crate::web::{format_date, render};
use crate::OrderDelivery;
use bilibi_database::Result;
use bilibi_ui::{status_badge, BadgeKind, Html};

#[derive(askama::Template)]
#[template(path = "order_due.html")]
struct Due {
    fold_id: String,
    day: String,
    counts: String,
    late: Html,
    earliest: String,
    lines: Vec<Html>,
}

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
    let late = match row.overdue_lines {
        0 => Html::EMPTY,
        1 => status_badge(BadgeKind::Danger, "1 line overdue"),
        count => status_badge(BadgeKind::Danger, &format!("{count} lines overdue")),
    };
    let mut body = Vec::with_capacity(lines.len());
    for (line, due) in &lines {
        let remaining = bilibi_locale::quantity(line.quantity - line.received_quantity);
        body.push(render(&super::super::lists::TwoLineCell {
            first: &format!(
                "{} · Line {} · {}",
                date(*due),
                line.line_number,
                line.description
            ),
            second: Some(&format!("{remaining} {} remaining", line.unit)),
        })?);
    }
    render(&Due {
        fold_id: format!("order-due-{}", row.order.id),
        day: date(row.next_due.as_deref()),
        counts: counts.join(" · "),
        late,
        earliest: format!(
            "Line {} · {} · {} {}",
            first.line_number,
            first.description,
            bilibi_locale::quantity(first.quantity - first.received_quantity),
            first.unit
        ),
        lines: body,
    })
}
