//! One purchase request at `/supply-chain/purchase-requests/{id}`. The list
//! stays the only menu item; this page is where search and the list open a
//! request, including its custom field values.
use super::lists::{columns, table};
use super::{render, Core, Flash};
use crate::{Request, RequestLine, RequestStatus};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, EmptyState, Fact, Facts, FlashMap, FlexRow, Html, ListColumns,
    ListSpec, ListState, RecordLink,
};
use std::{collections::HashMap, sync::Arc};

const REQUESTS_PATH: &str = "/supply-chain/purchase-requests";

#[derive(Template)]
#[template(path = "request.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    request: Option<&'a Request>,
    back: Html,
    facts: Html,
    lines: Html,
    missing: Html,
}

pub(super) struct RequestPage {
    core: Arc<Core>,
    id: i64,
    request: Option<Request>,
    custom_line: String,
    display: bilibi_datetime::DisplayContext,
    flash: Flash,
}

impl RequestPage {
    pub(super) fn new(core: Arc<Core>, path: &HashMap<String, String>) -> Self {
        Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            request: None,
            custom_line: String::new(),
            display: bilibi_datetime::DisplayContext::anonymous(),
            flash: Flash::default(),
        }
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.display = self.core.display_context(db, scope).await?;
        self.request = match self
            .core
            .purchasing
            .get_request_in_tenant(db, scope, self.id)
            .await
        {
            Ok(request) => request,
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        let fields = self
            .request
            .as_ref()
            .map(|request| request.custom_fields.clone());
        self.custom_line = if let Some(fields) = fields {
            let definitions = crate::custom::definitions(db, scope, crate::custom::REQUEST).await?;
            crate::custom::inline(&fields, &definitions)
        } else {
            String::new()
        };
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = render(&BackLink {
            href: REQUESTS_PATH,
            title: "Back to purchase requests",
            ..BackLink::default()
        })?;
        let mut header_actions = Html::EMPTY;
        if let Some(approval_id) = self.request.as_ref().and_then(|r| r.approval_request_id) {
            let approval_btn = render(&Button {
                href: &format!("/workflow/approvals/{approval_id}"),
                body: Html::text("Open approval"),
                ..Button::default()
            })?;
            header_actions.push(&approval_btn);
        }
        header_actions.push(&back);
        let missing = render(
            &EmptyState::missing(
                "This purchase request is not available.",
                "It may belong to another company, or the link is out of date.",
            )
            .id("request-missing")
            .action(render(&Button {
                href: REQUESTS_PATH,
                body: Html::text("Back to purchase requests"),
                ..Button::default()
            })?),
        )?;
        let Some(request) = &self.request else {
            return View {
                flash: self.flash.map(),
                request: None,
                back: header_actions,
                facts: Html::EMPTY,
                lines: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let custom = self.custom_line.clone();
        let mut items = vec![
            ("Status", status_label(request.status.as_str())),
            (
                "Needed by",
                request
                    .needed_on
                    .as_deref()
                    .map_or_else(|| "—".into(), |d| super::format_date(&self.display, d)),
            ),
            (
                "Justification",
                request.justification.clone().unwrap_or_else(|| "—".into()),
            ),
        ];
        if let Some(cat) = &request.category {
            items.push(("Category", cat.clone()));
        }
        if let Some(curr) = &request.currency_code {
            items.push((
                "Estimated total",
                format!(
                    "{curr} {}",
                    bilibi_locale::money(request.estimated_total(), request.minor_units)
                ),
            ));
        }
        if let Some(aid) = request.approval_request_id {
            items.push(("Approval", format!("Workflow approval #{aid}")));
        }
        if !custom.is_empty() {
            items.push(("Custom fields", custom));
        }
        let facts = render(&Facts {
            id: "request-facts",
            items: items
                .into_iter()
                .map(|(title, value)| Fact {
                    title,
                    value: Html::text(&value),
                    ..Fact::default()
                })
                .collect(),
        })?;
        let columns = ListColumns::mount(
            "request-lines-table",
            columns(
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("unit", "Unit"),
                    ("estimated_unit_price", "Est. unit price"),
                    ("item", "Item reference"),
                ],
                &["quantity", "estimated_unit_price"],
            ),
        )
        .map_err(|_| Error::Internal)?;
        let list = ListState::parse(
            &HashMap::new(),
            ListSpec::default().shared().expect("request lines"),
        )
        .map_err(|_| Error::Internal)?;
        let rows = request
            .lines
            .iter()
            .map(|line: &RequestLine| {
                Ok(FlexRow::new(line.id.to_string())
                    .slot("number", Html::text(&line.line_number.to_string()))
                    .slot("description", Html::text(&line.description))
                    .slot("quantity", Html::text(&super::format_qty(line.quantity)))
                    .slot("unit", Html::text(&line.unit))
                    .slot(
                        "estimated_unit_price",
                        Html::text(
                            &line
                                .estimated_unit_price
                                .map(super::format_price)
                                .unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .slot(
                        "item",
                        Html::text(line.external_item_ref.as_deref().unwrap_or("—")),
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let lines = table(
            "request-lines-table",
            "Request lines",
            "request_lines_grid",
            &columns,
            &list,
            rows,
            false,
            EmptyState::missing("No lines yet", "A draft can be saved before it has lines."),
        )?;
        View {
            flash: self.flash.map(),
            request: self.request.as_ref(),
            back: header_actions,
            facts,
            lines,
            missing,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

pub(super) fn address(id: i64) -> String {
    format!("{REQUESTS_PATH}/{id}")
}

pub(super) fn number_link(framed: bool, request: &Request) -> Result<Html> {
    let href = address(request.id);
    let id = request.id.to_string();
    render(&RecordLink {
        workspace: framed,
        kind: crate::MODULE,
        record_id: &id,
        href: &href,
        class: "text-link hover:underline",
        body: Html::text(&format!("PR #{}", request.request_number)),
    })
}

/// A status as a person reads it.
pub(super) fn status_label(status: &str) -> String {
    let words = status.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The badge tone a request status uses.
pub(super) fn status_kind(status: RequestStatus) -> bilibi_ui::BadgeKind {
    use bilibi_ui::BadgeKind;
    match status {
        RequestStatus::Draft => BadgeKind::Neutral,
        RequestStatus::Submitted => BadgeKind::Warning,
        RequestStatus::Approved => BadgeKind::Success,
        RequestStatus::Rejected | RequestStatus::Cancelled => BadgeKind::Danger,
    }
}

impl LiveState<Scope, Error> for RequestPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(payload) = request.input {
                let kind = super::text(payload, "type");
                if kind != "clear-flash" && kind != "request_lines_grid" {
                    return Err(Error::Invalid);
                }
                if kind != "clear-flash" {
                    self.load(request.db, request.scope).await?;
                    return Ok(LiveBody {
                        html: self.render()?,
                        ..LiveBody::default()
                    });
                }
                self.flash
                    .clear(payload.get("key").and_then(serde_json::Value::as_str));
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                ..LiveBody::default()
            })
        })
    }
}
