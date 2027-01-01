//! One purchase return at `/supply-chain/purchase-returns/{id}`: post directly
//! when the company has no published purchase-return approval rule, send to
//! Base Workflow when a rule is active, or cancel an open return not awaiting
//! Workflow approval.
use super::lists::{columns, table};
use super::order_panels::{resolve_panels, HostedPanel};
use super::returns::{label, PATH};
use super::{capabilities_in, render, text, Core, Flash};
use crate::{GoodsReturn, ReturnStatus, MANAGE_ORDERS};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BackLink, Button, ButtonVariant, EmptyState, Fact, Facts, FlashMap, FlexRow, Html,
    ListColumns, ListSpec, ListState, LivePanelStack, RecordLink,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

#[derive(Template)]
#[template(path = "return_actions.html")]
struct Actions {
    buttons: Vec<Html>,
    blocked: Option<String>,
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
    panels: Html,
    missing: Html,
}

pub(super) struct ReturnPage {
    core: Arc<Core>,
    id: i64,
    goods: Option<GoodsReturn>,
    currency_code: String,
    /// The decimals of the order's money.
    minor_units: u32,
    can_manage: bool,
    blocked: Option<String>,
    review: Option<crate::return_approval::SubmitReview>,
    actors: HashMap<i64, String>,
    panels: Vec<HostedPanel>,
    flash: Flash,
}

impl ReturnPage {
    pub(super) fn new(core: Arc<Core>, path: &HashMap<String, String>) -> Self {
        Self {
            core,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            goods: None,
            currency_code: String::new(),
            minor_units: crate::money::DEFAULT_MINOR_UNITS,
            can_manage: false,
            blocked: None,
            review: None,
            actors: HashMap::new(),
            panels: Vec::new(),
            flash: Flash::default(),
        }
    }

    fn submittable(goods: &GoodsReturn) -> bool {
        !goods.lines.is_empty()
            && !goods.approval_pending
            && matches!(goods.status, ReturnStatus::Draft | ReturnStatus::Submitted)
    }

    async fn grant(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let grants = match &self.goods {
            Some(goods) => capabilities_in(db, scope, goods.company_id).await?,
            None => Default::default(),
        };
        self.can_manage = grants.contains(MANAGE_ORDERS);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.review = None;
        self.blocked = None;
        self.goods = match self
            .core
            .purchasing
            .get_return_in_tenant(db, scope, self.id)
            .await
        {
            Ok(goods) => goods,
            Err(Error::NotFound | Error::Forbidden) => None,
            Err(error) => return Err(error),
        };
        self.grant(db, scope).await?;
        self.panels.clear();
        if let Some(goods) = &self.goods {
            self.panels = resolve_panels(
                db,
                scope,
                &self.core.panels,
                super::RETURN_PANELS,
                goods.id,
                goods.company_id,
                goods.status.as_str(),
            )
            .await?;
            let purchasing = &self.core.purchasing;
            if let Some(order) = purchasing
                .get_order_in_tenant(db, scope, goods.order_id)
                .await?
            {
                self.minor_units = order.minor_units;
                self.currency_code.clone_from(&order.currency_code);
                if self.can_manage && Self::submittable(goods) {
                    // Bind the button to exactly the lines, currency and rule on screen.
                    let c = db.get_mut_to_read().await?;
                    let tx = c.transaction().await?;
                    if let Err(why) =
                        crate::returns::check_returnable_order(&*tx, scope, goods, &order).await?
                    {
                        self.blocked = Some(why.text());
                    } else {
                        match crate::return_approval::review_submit(
                            &tx,
                            scope,
                            goods.company_id,
                            goods,
                            &order,
                        )
                        .await
                        {
                            Ok(review) => self.review = Some(review),
                            Err(Error::Forbidden) => {}
                            Err(_) => self.flash.error(
                                "Check the purchase return approval rule before continuing.",
                            ),
                        }
                    }
                    tx.commit().await?;
                }
            }
            let ids = [
                Some(goods.created_by_user_id),
                goods.created_by_impersonator_id,
                goods.submitted_by_user_id,
                goods.posted_by_user_id,
            ]
            .into_iter()
            .flatten();
            self.actors = self.core.resolve_users(db, scope, ids).await?;
        } else {
            self.actors.clear();
        }
        Ok(())
    }

    async fn act(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        self.grant(db, scope).await?;
        if !self.can_manage {
            self.flash.forbidden("change purchase returns");
            return Ok(());
        }
        let Some(goods) = self.goods.as_ref() else {
            self.flash.error(crate::Refusal::ReturnNotFound.text());
            return Ok(());
        };
        let mut input = json!({"company_id": goods.company_id, "return_id": goods.id});
        let event = text(payload, "type");
        let (contract, message) = match event {
            "submit_return" => {
                let Some(review) = self
                    .review
                    .take()
                    .filter(|r| r.expected == text(payload, "expected"))
                else {
                    self.flash.error(crate::Refusal::RuleChanged.text());
                    return Ok(());
                };
                input["expected"] = json!(review.expected);
                let message = if review.requires_approval {
                    "Return sent for approval."
                } else {
                    "Return posted."
                };
                (crate::agent_contracts::RETURN_SUBMIT, message)
            }
            "cancel_return" => (crate::agent_contracts::RETURN_CANCEL, "Return cancelled."),
            _ => return Ok(()),
        };
        match super::calls::submit(db, &self.core, scope, credential, event, contract, input)
            .await?
        {
            Ok(_) => self.flash.success(message),
            Err(message) => self.flash.error(message),
        }
        Ok(())
    }

    fn formatted_total(&self, goods: &GoodsReturn) -> String {
        let total = crate::return_approval::return_total(goods, self.minor_units);
        let amount = bilibi_locale::money(total, self.minor_units);
        if self.currency_code.is_empty() {
            amount
        } else {
            format!("{} {amount}", self.currency_code)
        }
    }

    pub(super) fn render(&self) -> Result<String> {
        let back_link = render(&BackLink {
            href: PATH,
            title: "Back to purchase returns",
            ..BackLink::default()
        })?;
        let mut header_actions = Html::EMPTY;
        if let Some(approval_id) = self.goods.as_ref().and_then(|g| g.approval_request_id) {
            let approval_btn = render(&Button {
                id: "return-open-approval",
                href: &format!("/workflow/approvals/{approval_id}"),
                body: Html::text("Open approval"),
                ..Button::default()
            })?;
            header_actions.push(&approval_btn);
        }
        header_actions.push(&back_link);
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
                back: header_actions,
                facts: Html::EMPTY,
                lines: Html::EMPTY,
                actions: Html::EMPTY,
                panels: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let order_href = format!("/supply-chain/purchase-orders/{}", goods.order_id);
        let mut items = vec![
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
                value: Html::text(if goods.approval_pending {
                    "Waiting for approval"
                } else {
                    label(goods.status)
                }),
                ..Fact::default()
            },
            Fact {
                title: "Total",
                value: Html::text(&self.formatted_total(goods)),
                ..Fact::default()
            },
            Fact {
                title: "Reason",
                value: Html::text(goods.reason.as_deref().unwrap_or("—")),
                ..Fact::default()
            },
        ];
        if goods.status == ReturnStatus::Posted {
            if let Some(poster) = goods.posted_by_user_id {
                let title = if goods.approval_request_id.is_some() {
                    "Approved by"
                } else {
                    "Posted by"
                };
                items.push(Fact {
                    title,
                    value: Html::text(&super::actor_label(&self.actors, poster, None)),
                    ..Fact::default()
                });
            }
        }
        let facts = render(&Facts {
            id: "return-facts",
            items,
        })?;
        let rows = goods
            .lines
            .iter()
            .map(|line| {
                Ok(FlexRow::new(line.id.to_string())
                    .slot("description", Html::text(&line.description))
                    .slot(
                        "quantity",
                        Html::text(&bilibi_locale::quantity(line.quantity)),
                    )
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
            EmptyState::missing("No lines", ""),
        )?;
        let mut buttons = Vec::new();
        if let Some(review) = &self.review {
            buttons.push(render(&Button {
                id: "return-submit",
                button_type: "button",
                event: "submit_return",
                name: "expected",
                value: &review.expected,
                variant: ButtonVariant::Primary,
                body: Html::text(if review.requires_approval {
                    "Send for approval"
                } else {
                    "Post return"
                }),
                ..Button::default()
            })?);
        }
        if self.can_manage
            && !goods.approval_pending
            && matches!(goods.status, ReturnStatus::Draft | ReturnStatus::Submitted)
        {
            buttons.push(render(&Button {
                id: "return-cancel",
                button_type: "button",
                event: "cancel_return",
                variant: ButtonVariant::Danger,
                body: Html::text("Cancel return"),
                ..Button::default()
            })?);
        }
        let actions = if buttons.is_empty() {
            Html::EMPTY
        } else {
            render(&Actions {
                buttons,
                blocked: self.blocked.clone(),
            })?
        };
        let panel_ids: Vec<&str> = self.panels.iter().map(|p| p.spec.id.as_str()).collect();
        let panels = if panel_ids.is_empty() {
            Html::EMPTY
        } else {
            render(&LivePanelStack {
                parts: &[],
                panel_ids: &panel_ids,
            })?
        };
        DetailView {
            flash: self.flash.map(),
            goods: self.goods.as_ref(),
            back: header_actions,
            facts,
            lines,
            actions,
            panels,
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
                    "submit_return" | "cancel_return" => {
                        self.act(request.db, request.scope, request.credential, payload)
                            .await?;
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

    fn panels(&self) -> Vec<PanelSpec> {
        self.panels.iter().map(|panel| panel.spec.clone()).collect()
    }
}
