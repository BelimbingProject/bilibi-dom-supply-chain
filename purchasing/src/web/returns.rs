//! Purchase returns list and draft form at `/supply-chain/purchase-returns`.
//! The single-return page at `/supply-chain/purchase-returns/{id}` lives in
//! `return_detail.rs`.
use super::lists::{browse_of, columns, paged_table, realign, with_pages};
use super::{can, id, render, text, Core, Flash};
use crate::{GoodsReturn, Order, OrderStatus, ReturnStatus, CONFIGURE, MANAGE_ORDERS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, Button, ColumnsOutcome, EmptyState, Field, FlashMap, FlexRow, Html,
    InputKind, ListColumns, ListSpec, ListState, RecordLink, SortDir, StatusKind,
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
    lines: Vec<Field>,
    company: Html,
    company_filter: Html,
    returns: Html,
}

pub(super) struct Returns {
    core: Arc<Core>,
    framed: bool,
    can_manage: bool,
    can_configure: bool,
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
            can_configure: false,
            creating: form.contains_key("return[order_id]"),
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
                    &["lines"],
                ),
            )
            .map_err(|_| Error::Internal)?,
            rows_changed: true,
            flash: Flash::default(),
            redirect: None,
        })
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let capabilities = super::capabilities(db, &self.core, scope).await?;
        self.can_manage = capabilities.contains(MANAGE_ORDERS);
        self.can_configure = capabilities.contains(CONFIGURE);
        self.creating &= self.can_manage;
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
        if self.creating {
            // The order link carries a record id. The form always shows the
            // company's own order number, which may be different.
            if let Some(id) = self
                .form
                .remove("return[order_id]")
                .and_then(|v| params::positive_id(Some(&v)))
            {
                match purchasing.get_order_in_tenant(db, scope, id).await {
                    Ok(Some(order)) => {
                        self.form
                            .insert("return[company_id]".into(), order.company_id.to_string());
                        self.form.insert(
                            "return[order_number]".into(),
                            order.order_number.to_string(),
                        );
                    }
                    Ok(None) | Err(Error::NotFound | Error::Forbidden) => {
                        self.flash.error("Choose another purchase order.")
                    }
                    Err(error) => return Err(error),
                }
            }
            super::ensure_form_company(
                &mut self.form,
                "return[company_id]",
                &self.companies,
                reached
                    .selected
                    .or_else(|| scope.current_company().map(|id| id.get())),
            );
            let company = super::chosen_company(
                &self.companies,
                self.form.get("return[company_id]").map(String::as_str),
            );
            let number =
                params::positive_id(self.form.get("return[order_number]").map(String::as_str));
            // Keep the fields the buyer saw until they change orders. A receipt
            // reversal during a refresh must not remove a quantity from the
            // next submit. The shared write checks every line under lock.
            if !self.order.as_ref().is_some_and(|order| {
                Some(order.company_id) == company && Some(order.order_number) == number
            }) {
                self.order = match (company, number) {
                    (Some(company), Some(number)) => {
                        purchasing
                            .find_order_by_number(db, scope, company, number)
                            .await?
                    }
                    _ => None,
                };
            }
        } else {
            self.order = None;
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
                    self.form.remove("return[order_number]");
                }
                if self.order.as_ref().is_some_and(|order| {
                    Some(order.order_number)
                        != params::positive_id(
                            self.form.get("return[order_number]").map(String::as_str),
                        )
                }) {
                    self.form
                        .retain(|name, _| !name.starts_with("return[quantity]["));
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
        if self.form.iter().any(|(name, value)| {
            name.starts_with("return[quantity][")
                && !value.trim().is_empty()
                && payload.get(name).and_then(Value::as_str).is_none()
        }) {
            self.flash
                .error("Check the missing quantity before saving.");
            return Ok(());
        }
        self.capture(payload);
        let company = super::chosen_company(
            &self.companies,
            self.form.get("return[company_id]").map(String::as_str),
        );
        let Some(company) = company else {
            self.creating = true;
            super::missing_company(&mut self.flash);
            return Ok(());
        };
        let Some(order) = self.order.as_ref().filter(|o| {
            o.company_id == company && Some(o.order_number) == id(payload, "return[order_number]")
        }) else {
            self.flash
                .error("Enter the number of a purchase order with received goods.");
            return Ok(());
        };
        let mut quantities: Vec<_> = self
            .form
            .iter()
            .filter_map(|(key, value)| {
                let line = key.strip_prefix("return[quantity][")?.strip_suffix(']')?;
                let quantity = value.trim();
                (!quantity.is_empty())
                    .then(|| (params::positive_id(Some(line)).unwrap_or(0), quantity))
            })
            .collect();
        quantities.sort_unstable_by_key(|&(line, _)| line);
        let lines: Vec<_> = quantities
            .into_iter()
            .map(|(line, quantity)| json!({"order_line_id": line, "quantity": quantity}))
            .collect();
        if lines.is_empty() {
            self.flash.error("Enter the quantity to return.");
            return Ok(());
        }
        let body = json!({
            "company_id": company,
            "order_id": order.id,
            "reason": text(payload, "return[reason]"),
            "lines": lines,
        });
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
                    format!("Return #{number} saved as a draft."),
                ));
            }
            Err(message) => {
                self.creating = true;
                self.flash.error(message);
            }
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let number = value("return[order_number]");
        let lines: Vec<Field> = self
            .order
            .iter()
            .filter(|o| {
                !o.opening
                    && matches!(
                        o.status,
                        OrderStatus::PartiallyReceived | OrderStatus::Closed
                    )
            })
            .flat_map(|order| order.lines.iter())
            .filter(|line| line.received_quantity > Decimal::ZERO)
            .map(|line| {
                let name = format!("return[quantity][{}]", line.id);
                Field::named(&name)
                    .id(format!("return_quantity_{}", line.id))
                    .label(format!("{}. {}", line.line_number, line.description))
                    .hint(format!(
                        "Received {} {}",
                        super::format_qty(line.received_quantity),
                        line.unit
                    ))
                    .attr("inputmode", "decimal")
                    .value(value(&name))
            })
            .collect();
        let order_field = Field::in_form("return", "order_number")
            .label("Purchase order number")
            .attr("inputmode", "numeric")
            .required()
            .value(&number)
            .hint(match &self.order {
                None if number.trim().is_empty() => String::new(),
                None => "Check the order number and company.".into(),
                Some(_) if lines.is_empty() => "Choose an order with goods you can return.".into(),
                Some(order) => order
                    .supplier
                    .as_ref()
                    .map(|s| s.name.clone())
                    .unwrap_or_default(),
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
        let mut fields = vec![
            order_field,
            Field::in_form("return", "reason")
                .label("Reason")
                .required()
                .kind(InputKind::Textarea)
                .value(value("return[reason]")),
        ];
        // Leave the preselected company picker closed when the dialog opens.
        fields[usize::from(self.order.is_some())].attrs.autofocus = true;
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
                    .slot(
                        "status",
                        render(&Badge::status(
                            status_kind(goods.status),
                            if goods.approval_pending {
                                "Waiting for approval"
                            } else {
                                label(goods.status)
                            },
                        ))?,
                    )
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
                    ""
                },
            ),
        )?;
        let selected = self.company_query.as_deref().unwrap_or("");
        let mut actions = Html::EMPTY;
        if self.can_configure {
            let mut rules_query =
                HashMap::from([("case".to_owned(), crate::RETURN_APPROVAL_CASE.to_owned())]);
            if !selected.is_empty() {
                rules_query.insert("company".to_owned(), selected.to_owned());
            }
            let rules_href = params::address("/workflow/approval-rules", &rules_query);
            actions.push(&render(&Button {
                id: "return-approval-rules",
                href: &rules_href,
                body: Html::text("Approval rules"),
                ..Button::default()
            })?);
        }
        if self.can_manage {
            actions.push(&super::lists::create_action(
                "open-return",
                "Purchase return",
                "open_return",
            )?);
        }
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

pub(super) fn status_kind(status: ReturnStatus) -> BadgeKind {
    match status {
        ReturnStatus::Draft | ReturnStatus::Cancelled => BadgeKind::Neutral,
        ReturnStatus::Submitted => BadgeKind::Warning,
        ReturnStatus::Posted => BadgeKind::Success,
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
