//! Purchase returns list and draft form at `/supply-chain/purchase-returns`.
//! The single-return page at `/supply-chain/purchase-returns/{id}` lives in
//! `return_detail.rs`.
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::{can, id, render, text, Core, Flash};
use crate::{GoodsReturn, Order, OrderStatus, ReturnStatus, MANAGE_ORDERS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, Choice, ColumnsOutcome, EmptyState, Field, FlashMap, FlexRow, Html, InputKind,
    ListColumns, ListSpec, ListState, RecordLink, SortDir, StatusKind,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

pub(super) const PATH: &str = "/supply-chain/purchase-returns";
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    with_pages(ListSpec {
        sortable: ["company", "number", "order", "status", "reason", "lines"]
            .into_iter()
            .map(|column| {
                (
                    column.to_owned(),
                    if column == "number" {
                        SortDir::Desc
                    } else {
                        SortDir::Asc
                    },
                )
            })
            .collect::<BTreeMap<_, _>>(),
        default_sort: Some("number".into()),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    })
    .shared()
    .expect("purchase return list spec")
});

#[derive(Template)]
#[template(path = "returns.html")]
struct ListView<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    fields: Vec<Field>,
    lines: Vec<[Field; 2]>,
    company: Html,
    company_filter: Html,
    returns: Html,
}

pub(super) struct Returns {
    core: Arc<Core>,
    framed: bool,
    can_manage: bool,
    creating: bool,
    form: HashMap<String, String>,
    order: Option<Order>,
    returns: Vec<GoodsReturn>,
    total: i64,
    companies: Vec<super::CompanyName>,
    company_query: Option<String>,
    company_search: String,
    list: ListState,
    columns: ListColumns,
    rows_changed: bool,
    flash: Flash,
    redirect: Option<(String, String)>,
}

impl Returns {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        let mut form = HashMap::new();
        if let Some(order) = query.get("order").filter(|value| !value.is_empty()) {
            form.insert("return[order_id]".into(), order.clone());
        }
        Ok(Self {
            core,
            framed,
            can_manage: false,
            creating: false,
            form,
            order: None,
            returns: Vec::new(),
            total: 0,
            companies: Vec::new(),
            company_query: query.get("company").cloned(),
            company_search: String::new(),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            columns: ListColumns::mount(
                "purchase-returns-table",
                columns(
                    &[
                        ("company", "Company"),
                        ("number", "Number"),
                        ("order", "Order"),
                        ("status", "Status"),
                        ("reason", "Reason"),
                        ("lines", "Lines"),
                    ],
                    &[],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            flash: Flash::default(),
            redirect: None,
        })
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
        let purchasing = &self.core.purchasing;
        let reached = super::reach(
            purchasing,
            db,
            scope,
            crate::VIEW,
            self.company_query.is_some(),
            self.company_query.as_deref().unwrap_or(""),
        )
        .await?;
        self.company_query = Some(
            reached
                .selected
                .map(|id| id.to_string())
                .unwrap_or_default(),
        );
        let listed = super::listed_ids(&reached);
        self.companies = reached.companies;
        let order_id = self
            .form
            .get("return[order_id]")
            .and_then(|value| value.parse().ok())
            .filter(|id: &i64| *id > 0);
        self.order = match order_id {
            Some(order_id) => match purchasing.get_order_in_tenant(db, scope, order_id).await {
                Ok(order) => order,
                Err(Error::NotFound | Error::Forbidden) => None,
                Err(error) => return Err(error),
            },
            None => None,
        };
        if let Some(order) = &self.order {
            self.form
                .entry("return[company_id]".to_owned())
                .or_insert_with(|| order.company_id.to_string());
        }
        if self.creating {
            super::ensure_form_company(
                &mut self.form,
                "return[company_id]",
                &self.companies,
                scope.current_company().map(|id| id.get()),
            );
        }
        if let Some(order) = &self.order {
            let chosen = self
                .form
                .get("return[company_id]")
                .and_then(|value| value.parse::<i64>().ok());
            if chosen.is_some_and(|company| company != order.company_id) {
                self.order = None;
            }
        }
        if !self.rows_changed {
            return Ok(());
        }
        let mut page = super::or_page(
            purchasing
                .browse_returns(db, scope, &listed, &browse_of(&self.list))
                .await,
        )?;
        if realign(&mut self.list, page.total) {
            page = super::or_page(
                purchasing
                    .browse_returns(db, scope, &listed, &browse_of(&self.list))
                    .await,
            )?;
        }
        self.total = page.total;
        self.returns = page.rows;
        self.columns
            .load(&self.returns, |goods| goods.id.to_string());
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "returns_grid" => {
                self.rows_changed = false;
                if let ColumnsOutcome::Sort(column) = self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                ) {
                    if !self.list.next_sort(&column) {
                        return Err(Error::Invalid);
                    }
                    self.rows_changed = true;
                }
            }
            "page" => {
                self.list
                    .put_page(payload.get("page").and_then(Value::as_str));
            }
            "clear-flash" => {
                self.rows_changed = false;
                self.flash.clear(payload.get("key").and_then(Value::as_str));
            }
            "filters" => {
                let posted = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(value) = posted.get("company") {
                    self.company_query = Some(value.clone());
                }
                if let Some(value) = posted.get("company_search") {
                    self.company_search = value.clone();
                }
                self.list.apply_filters(&posted);
            }
            "return_form" => {
                self.rows_changed = false;
                let previous = self.form.get("return[company_id]").cloned();
                self.capture(payload);
                if previous.as_deref() != self.form.get("return[company_id]").map(String::as_str) {
                    self.form.remove("return[order_id]");
                    self.form.retain(|key, _| !key.contains("[order_line_id]"));
                }
            }
            "open_return" | "close_return" => {
                self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
                self.rows_changed = false;
                if !self.can_manage {
                    self.creating = false;
                    self.flash.forbidden("change purchase orders");
                } else {
                    self.creating = text(payload, "type") == "open_return";
                }
            }
            "save_return" => {
                self.can_manage = can(db, &self.core, scope, MANAGE_ORDERS).await?;
                if !self.can_manage {
                    self.flash.forbidden("change purchase orders");
                    return Ok(());
                }
                self.save(db, scope, credential, payload).await?;
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let order_kept = self.form.get("return[order_id]").cloned();
        self.form = payload
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| key.starts_with("return["))
            .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned())))
            .take(32)
            .collect();
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let lines: Vec<Value> = (0..5)
            .filter_map(|row| {
                let line_key = format!("return[lines][{row}][order_line_id]");
                let quantity = value(&format!("return[lines][{row}][quantity]"));
                let order_line_id = params::positive_id(Some(self.form.get(&line_key)?.as_str()));
                if order_line_id.is_none() && quantity.trim().is_empty() {
                    return None;
                }
                Some(json!({
                    "order_line_id": order_line_id.unwrap_or(0),
                    "quantity": quantity,
                }))
            })
            .collect();
        let company = super::chosen_company(
            &self.companies,
            self.form.get("return[company_id]").map(String::as_str),
        );
        let Some(company) = company else {
            self.creating = true;
            super::missing_company(&mut self.flash);
            return Ok(());
        };
        let mut body = json!({
            "company_id": company,
            "reason": value("return[reason]"),
            "lines": lines,
        });
        if let Some(order_id) = id(payload, "return[order_id]") {
            body["order_id"] = json!(order_id);
        }
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "save_return",
            crate::agent_contracts::RETURN_SAVE,
            body,
        )
        .await?
        {
            Ok(saved) => {
                let id = saved.number("id")?;
                let number = saved.number("return_number")?;
                self.creating = false;
                self.redirect = Some((
                    format!("{PATH}/{id}"),
                    format!("Return {number} saved as a draft."),
                ));
            }
            Err(message) => {
                self.creating = true;
                if !self.form.contains_key("return[order_id]") {
                    if let Some(order) = order_kept {
                        self.form.insert("return[order_id]".into(), order);
                    }
                }
                self.flash.error(message);
            }
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let received = self
            .order
            .as_ref()
            .filter(|order| !order.opening)
            .map(|order| {
                order
                    .lines
                    .iter()
                    .filter(|line| {
                        line.received_quantity > Decimal::ZERO
                            && line.superseded_by_amendment_id.is_none()
                    })
                    .map(|line| {
                        Choice::new(
                            format!(
                                "Line {} {} — received {}",
                                line.line_number, line.description, line.received_quantity
                            ),
                            line.id.to_string(),
                        )
                    })
                    .collect::<Vec<_>>()
            });
        let order_field = Field::in_form("return", "order_id")
            .label("Purchase order")
            .required()
            .value(value("return[order_id]"))
            .hint(match &self.order {
                Some(order) if order.opening => "This is an opening order. It cannot be returned.",
                Some(order)
                    if matches!(
                        order.status,
                        OrderStatus::PartiallyReceived | OrderStatus::Closed
                    ) =>
                {
                    "Lines below are the ones this order has received."
                }
                Some(_) => "Only a partially received or closed order can be returned.",
                None => "Open Return goods on the purchase order to list received lines.",
            });
        let company = super::company_combobox(
            "return-company",
            "return[company_id]",
            &self.companies,
            &value("return[company_id]"),
        )?;
        let company_filter = super::list_toolbar(
            "return-filters",
            "return-search",
            "Search purchase returns",
            "Return number, order or reason",
            &self.list,
            &self.companies,
            self.company_query.as_deref().unwrap_or(""),
            &self.company_search,
        )?;
        let fields = vec![
            order_field,
            Field::in_form("return", "reason")
                .label("Reason")
                .required()
                .kind(InputKind::Textarea)
                .value(value("return[reason]")),
        ];
        let lines = (0..5)
            .map(|row| {
                let line_name = format!("return[lines][{row}][order_line_id]");
                let quantity_name = format!("return[lines][{row}][quantity]");
                let line = Field::named(&line_name)
                    .id(format!("return_line_{row}_id"))
                    .label("Received line")
                    .aria_label(format!("Line {} order line", row + 1))
                    .value(value(&line_name));
                let line = match &received {
                    Some(options) => line
                        .kind(InputKind::Select)
                        .prompt("Choose a received line")
                        .options(options.clone()),
                    None => line.hint("The id of a received line on that order."),
                };
                let quantity = Field::named(&quantity_name)
                    .id(format!("return_line_{row}_quantity"))
                    .label("Quantity")
                    .aria_label(format!("Line {} quantity", row + 1))
                    .attr("inputmode", "decimal")
                    .value(value(&quantity_name))
                    .hint("Up to the quantity already received.");
                [line, quantity]
            })
            .collect();
        let rows = self
            .returns
            .iter()
            .map(|goods| {
                let href = format!("{PATH}/{}", goods.id);
                let order_href = format!("/supply-chain/purchase-orders/{}", goods.order_id);
                Ok(FlexRow::new(goods.id.to_string())
                    .slot(
                        "company",
                        Html::text(&super::company_name(&self.companies, goods.company_id)),
                    )
                    .slot(
                        "number",
                        render(&RecordLink {
                            workspace: self.framed,
                            kind: crate::MODULE,
                            record_id: &goods.id.to_string(),
                            href: &href,
                            class: "text-link hover:underline",
                            body: Html::text(&format!("Return #{}", goods.return_number)),
                        })?,
                    )
                    .slot(
                        "order",
                        render(&RecordLink {
                            workspace: self.framed,
                            kind: crate::MODULE,
                            record_id: &goods.order_id.to_string(),
                            href: &order_href,
                            class: "text-link hover:underline",
                            body: Html::text(&format!("PO #{}", goods.order_number)),
                        })?,
                    )
                    .slot("status", Html::text(label(goods.status)))
                    .slot("reason", Html::text(goods.reason.as_deref().unwrap_or("—")))
                    .slot("lines", Html::text(&goods.lines.len().to_string())))
            })
            .collect::<Result<Vec<_>>>()?;
        let searching = !self.list.search.trim().is_empty();
        let returns = paged_table(
            "purchase-returns-table",
            "Purchase returns",
            "returns_grid",
            &self.columns,
            &self.list,
            rows,
            false,
            &["number", "status", "order"],
            self.total,
            EmptyState::missing(
                if searching {
                    "No purchase returns match this search."
                } else {
                    "No purchase returns yet"
                },
                if searching {
                    "Try a return number, an order number or a reason."
                } else {
                    "Return goods from a partially received or closed purchase order."
                },
            ),
        )?;
        let actions = if self.can_manage {
            super::lists::create_action("open-return", "purchase return", "open_return")?
        } else {
            Html::EMPTY
        };
        ListView {
            flash: self.flash.map(),
            actions,
            creating: self.creating,
            fields,
            lines,
            company,
            company_filter,
            returns,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn capture(&mut self, payload: &Value) {
        self.form = payload
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| key.starts_with("return["))
            .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned())))
            .take(32)
            .collect();
    }
}

impl LiveState<Scope, Error> for Returns {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(query) => {
                    self.company_query = query.get("company").cloned();
                    self.list =
                        ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
            }
            self.load(request.db, request.scope).await?;
            let (redirect, flash) = self
                .redirect
                .take()
                .map_or((None, None), |(path, message)| {
                    (Some(path), Some((StatusKind::Success, message)))
                });
            let mut query = self.list.to_params();
            if let Some(company) = &self.company_query {
                query.insert("company".into(), company.clone());
            }
            Ok(LiveBody {
                html: self.render()?,
                query,
                rows: self.returns.len(),
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }
}

pub(super) fn label(status: ReturnStatus) -> &'static str {
    match status {
        ReturnStatus::Draft => "Draft",
        ReturnStatus::Submitted => "Submitted",
        ReturnStatus::Posted => "Posted",
        ReturnStatus::Cancelled => "Cancelled",
    }
}

/// The order-detail control that opens this list with the order filled in.
pub(super) fn return_goods_button(order_id: i64) -> Result<Html> {
    let href = format!("{PATH}?order={order_id}");
    render(&Button {
        id: "order-return-goods",
        href: &href,
        body: Html::text("Return goods"),
        ..Button::default()
    })
}
