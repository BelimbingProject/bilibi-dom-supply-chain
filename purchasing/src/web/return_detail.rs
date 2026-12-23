//! One purchase return at `/supply-chain/purchase-returns/{id}`. Submit, post
//! and cancel run at once. Posting needs someone other than the submitter.
use super::lists::{columns, table};
use super::returns::{label, PATH};
use super::{render, text, Core, Flash};
use crate::{GoodsReturn, ReturnStatus, APPROVE_ORDERS, MANAGE_ORDERS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, ButtonVariant, EmptyState, Fact, Facts, FlashMap, FlexRow, Html,
    ListColumns, ListSpec, ListState, RecordLink,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

#[derive(Template)]
#[template(path = "return_actions.html")]
struct Actions<'a> {
    buttons: Vec<Html>,
    note: &'a str,
}

#[derive(Template)]
#[template(path = "return.html")]
struct DetailView<'a> {
    flash: FlashMap<'a>,
    goods: Option<&'a GoodsReturn>,
    back: Html,
    facts: Html,
    lines: Html,
    actions: Html,
    missing: Html,
}

pub(super) struct ReturnPage {
    core: Arc<Core>,
    id: i64,
    goods: Option<GoodsReturn>,
    /// The decimals of the order's money.
    minor_units: u32,
    can_manage: bool,
    can_approve: bool,
    flash: Flash,
}

impl ReturnPage {
    pub(super) fn new(core: Arc<Core>, path: &HashMap<String, String>) -> Self {
        Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            goods: None,
            minor_units: crate::money::DEFAULT_MINOR_UNITS,
            can_manage: false,
            can_approve: false,
            flash: Flash::default(),
        }
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let grants = super::capabilities(db, &self.core, scope).await?;
        self.can_manage = grants.contains(MANAGE_ORDERS);
        self.can_approve = grants.contains(APPROVE_ORDERS);
        self.goods = match self
            .core
            .purchasing
            .get_return_in_tenant(db, scope, self.id)
            .await
        {
            Ok(goods) => goods,
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        if let Some(goods) = &self.goods {
            let purchasing = &self.core.purchasing;
            if let Some(order) = purchasing
                .get_order_in_tenant(db, scope, goods.order_id)
                .await?
            {
                self.minor_units = order.minor_units;
            }
        }
        Ok(())
    }

    async fn act(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        kind: &str,
    ) -> Result<()> {
        let (allowed, contract) = match kind {
            "post_return" => (self.can_approve, crate::agent_contracts::RETURN_POST),
            "submit_return" => (self.can_manage, crate::agent_contracts::RETURN_SUBMIT),
            "cancel_return" => (self.can_manage, crate::agent_contracts::RETURN_CANCEL),
            _ => return Err(Error::Invalid),
        };
        if !allowed {
            self.flash.forbidden("change purchase orders");
            return Ok(());
        }
        let message = match kind {
            "submit_return" => "Return submitted, and someone else posts it.",
            "post_return" => "Return posted, and received quantities now exclude these goods.",
            _ => "Return cancelled.",
        };
        let Some(company) = self
            .goods
            .as_ref()
            .map(|goods| goods.company_id)
            .filter(|company| *company > 0)
        else {
            self.flash.error("This purchase return is not available.");
            return Ok(());
        };
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            kind,
            contract,
            json!({ "company_id": company, "return_id": self.id }),
        )
        .await?
        {
            Ok(_) => self.flash.success(message),
            Err(message) => self.flash.error(message),
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = render(&BackLink {
            href: PATH,
            title: "Back to purchase returns",
            ..BackLink::default()
        })?;
        let missing = render(
            &EmptyState::missing(
                "This purchase return is not available.",
                "It may belong to another company, or the link is out of date.",
            )
            .id("return-missing")
            .action(render(&Button {
                href: PATH,
                body: Html::text("Back to purchase returns"),
                ..Button::default()
            })?),
        )?;
        let Some(goods) = &self.goods else {
            return DetailView {
                flash: self.flash.map(),
                goods: None,
                back,
                facts: Html::EMPTY,
                lines: Html::EMPTY,
                actions: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let order_href = format!("/supply-chain/purchase-orders/{}", goods.order_id);
        let facts = render(&Facts {
            id: "return-facts",
            items: vec![
                Fact {
                    title: "Order",
                    value: render(&RecordLink {
                        workspace: false,
                        kind: crate::MODULE,
                        record_id: &goods.order_id.to_string(),
                        href: &order_href,
                        class: "text-link hover:underline",
                        body: Html::text(&format!("Purchase order #{}", goods.order_number)),
                    })?,
                    ..Fact::default()
                },
                Fact {
                    title: "Status",
                    value: Html::text(label(goods.status)),
                    ..Fact::default()
                },
                Fact {
                    title: "Reason",
                    value: Html::text(goods.reason.as_deref().unwrap_or("—")),
                    ..Fact::default()
                },
            ],
        })?;
        let rows = goods
            .lines
            .iter()
            .map(|line| {
                Ok(FlexRow::new(line.id.to_string())
                    .slot("description", Html::text(&line.description))
                    .slot("quantity", Html::text(&super::format_qty(line.quantity)))
                    .slot("price", Html::text(&super::format_price(line.unit_price)))
                    .slot(
                        "amount",
                        Html::text(&bilibi_locale::money(
                            crate::money::line_total(
                                line.quantity,
                                line.unit_price,
                                self.minor_units,
                            ),
                            self.minor_units,
                        )),
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let columns = ListColumns::mount(
            "return-lines-table",
            columns(
                &[
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("price", "Unit price"),
                    ("amount", "Amount"),
                ],
                &["quantity", "price", "amount"],
            ),
        )
        .map_err(|_| Error::Internal)?;
        let list =
            ListState::parse(&HashMap::new(), columns_spec()).map_err(|_| Error::Internal)?;
        let lines = table(
            "return-lines-table",
            "Returned lines",
            "return_lines_grid",
            &columns,
            &list,
            rows,
            false,
            EmptyState::missing("No lines", "A return needs at least one received line."),
        )?;
        let mut buttons = Vec::new();
        let button = |id: &str, label: &str, event: &str, variant: ButtonVariant| {
            render(&Button {
                id,
                button_type: "button",
                event,
                variant,
                body: Html::text(label),
                ..Button::default()
            })
        };
        if self.can_manage && goods.status == ReturnStatus::Draft {
            buttons.push(button(
                "return-submit",
                "Submit",
                "submit_return",
                ButtonVariant::Primary,
            )?);
        }
        if self.can_approve && goods.status == ReturnStatus::Submitted {
            buttons.push(button(
                "return-post",
                "Post",
                "post_return",
                ButtonVariant::Primary,
            )?);
        }
        if self.can_manage && matches!(goods.status, ReturnStatus::Draft | ReturnStatus::Submitted)
        {
            buttons.push(button(
                "return-cancel",
                "Cancel return",
                "cancel_return",
                ButtonVariant::Danger,
            )?);
        }
        let note = match goods.status {
            ReturnStatus::Submitted => {
                "Someone other than the person who submitted this return posts it."
            }
            ReturnStatus::Posted => {
                "Return posted, so received quantities on the order exclude these goods."
            }
            ReturnStatus::Cancelled => "Return cancelled, keeping the number and lines.",
            ReturnStatus::Draft => "",
        };
        let actions = render(&Actions { buttons, note })?;
        DetailView {
            flash: self.flash.map(),
            goods: self.goods.as_ref(),
            back,
            facts,
            lines,
            actions,
            missing,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

fn columns_spec() -> Arc<ListSpec> {
    ListSpec::default().shared().expect("return line list spec")
}

impl LiveState<Scope, Error> for ReturnPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(payload) = request.input {
                match text(payload, "type") {
                    "clear-flash" => self.flash.clear(payload.get("key").and_then(Value::as_str)),
                    "return_lines_grid" => {}
                    kind @ ("submit_return" | "post_return" | "cancel_return") => {
                        self.act(request.db, request.scope, request.credential, kind)
                            .await?
                    }
                    _ => return Err(Error::Invalid),
                }
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                ..LiveBody::default()
            })
        })
    }
}
