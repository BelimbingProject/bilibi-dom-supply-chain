//! `/supply-chain/landed-costs`: list of landed cost allocations by status tab
//! in a FlexTable, plus the modal to draft a new landed cost over posted goods
//! receipts.
use super::lists::{columns, sort, Table};
use super::{capabilities, company_id, label, render, text, Core, Flash};
use crate::contributions::LANDED_COSTS_PATH;
use crate::{
    LandedCost, LandedCostKind, LandedCostQuery, LandedCostStatus, Receipt, ReceiptKind,
    ReceiptQuery, ReceiptStatus, MANAGE_RECEIPTS,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, Button, ButtonVariant, Choice, ColumnsOutcome, EmptyState, Field,
    Filter, FlashMap, FlexRow, Html, InputKind, ListColumns, ListSpec, ListState, MultiSelect,
    RecordLink, SortDir, Tab, Tabs,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, LazyLock},
};

const CHARGE_ROWS: usize = 3;
const TABS: [&str; 4] = ["all", "draft", "posted", "cancelled"];
const DENIED: &str = "You do not have permission to create landed costs.";

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("number".into(), SortDir::Desc),
            ("kind".into(), SortDir::Asc),
            ("effective_on".into(), SortDir::Desc),
            ("currency".into(), SortDir::Asc),
            ("charges".into(), SortDir::Desc),
            ("total".into(), SortDir::Desc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("number".into()),
        filters: BTreeMap::from([("status".into(), Filter::one_of(&TABS, "all"))]),
        param_names: ParamNames {
            sort_by: "sort".into(),
            sort_dir: "dir".into(),
            ..ParamNames::default()
        },
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("landed costs list spec")
});

#[derive(Template)]
#[template(path = "landed_costs.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    actions: Html,
    creating: bool,
    header_fields: Vec<Field>,
    notes: Field,
    receipts: Html,
    charge_rows: Vec<[Field; 5]>,
    tabs: Html,
    table: Html,
}

pub(super) struct LandedCosts {
    core: Arc<Core>,
    framed: bool,
    list: ListState,
    columns: ListColumns,
    can_manage: bool,
    creating: bool,
    form: HashMap<String, String>,
    selected_receipts: HashSet<i64>,
    items: Vec<LandedCost>,
    eligible_receipts: Vec<Receipt>,
    display: bilibi_datetime::DisplayContext,
    flash: Flash,
    redirect: Option<(String, String)>,
}

impl LandedCosts {
    pub(super) fn new(
        core: Arc<Core>,
        query: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        let list = ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
        let columns = ListColumns::mount(
            "landed-costs-table",
            columns(
                &[
                    ("number", "Number"),
                    ("kind", "Kind"),
                    ("effective_on", "Effective on"),
                    ("currency", "Currency"),
                    ("charges", "Charges"),
                    ("total", "Total allocated"),
                    ("status", "Status"),
                ],
                &["charges", "total"],
            ),
        )
        .map_err(|_| Error::Internal)?;
        let mut selected_receipts = HashSet::new();
        let mut creating = false;
        if let Some(rid) = params::positive_id(query.get("receipt").map(String::as_str)) {
            selected_receipts.insert(rid);
            creating = true;
        }
        Ok(Self {
            core,
            framed,
            list,
            columns,
            can_manage: false,
            creating,
            form: HashMap::new(),
            selected_receipts,
            items: Vec::new(),
            eligible_receipts: Vec::new(),
            display: bilibi_datetime::DisplayContext::anonymous(),
            flash: Flash::default(),
            redirect: None,
        })
    }

    fn tab(&self) -> &str {
        self.list
            .filters
            .get("status")
            .map_or("all", String::as_str)
    }

    pub(super) async fn load(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let granted = capabilities(db, scope).await?;
        self.can_manage = granted.contains(MANAGE_RECEIPTS);
        self.display = self.core.display_context(db, scope).await?;
        let company = company_id(scope)?;
        let query = LandedCostQuery {
            status: LandedCostStatus::parse(self.tab()),
            ..LandedCostQuery::default()
        };
        self.items = match self
            .core
            .receiving
            .list_landed_costs(db, scope, company, query)
            .await
        {
            Ok(rows) => rows,
            Err(Error::Forbidden | Error::NotFound) => Vec::new(),
            Err(e) => return Err(e),
        };
        if self.can_manage {
            let posted = match self
                .core
                .receiving
                .list_receipts(
                    db,
                    scope,
                    company,
                    ReceiptQuery {
                        status: Some(ReceiptStatus::Posted),
                        ..ReceiptQuery::default()
                    },
                )
                .await
            {
                Ok(rows) => rows,
                Err(Error::Forbidden | Error::NotFound) => Vec::new(),
                Err(e) => return Err(e),
            };
            self.eligible_receipts = posted
                .into_iter()
                .filter(|r| {
                    r.kind == ReceiptKind::Receipt
                        && !r.opening
                        && r.reversed_by_receipt_id.is_none()
                })
                .collect();
            if self
                .form
                .get("lc[currency_code]")
                .is_none_or(|v| v.is_empty())
            {
                if let Some(code) = self
                    .eligible_receipts
                    .iter()
                    .find(|r| self.selected_receipts.contains(&r.id))
                    .and_then(|r| r.currency_code.clone())
                {
                    self.form.insert("lc[currency_code]".into(), code);
                }
            }
        }
        self.columns.load(&self.items, |i| i.id.to_string());
        Ok(())
    }

    async fn save(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let granted = capabilities(db, scope).await?;
        if !granted.contains(MANAGE_RECEIPTS) {
            self.flash.error(DENIED);
            return Ok(());
        }
        let mut form: HashMap<String, String> = HashMap::new();
        let mut receipt_ids: Vec<i64> = Vec::new();
        let mut seen_receipts: HashSet<i64> = HashSet::new();
        if let Some(map) = payload.as_object() {
            for (k, v) in map {
                if k == "receipt_ids[]" {
                    if let Some(items) = v.as_array() {
                        for item in items {
                            if let Some(rid) = params::positive_id(item.as_str()) {
                                if seen_receipts.insert(rid) {
                                    receipt_ids.push(rid);
                                }
                            }
                        }
                    }
                } else if k.starts_with("lc[") {
                    if let Some(s) = v.as_str() {
                        form.insert(k.clone(), s.to_owned());
                    }
                }
            }
        }
        self.selected_receipts = seen_receipts;
        let val = |k: &str| form.get(k).cloned().unwrap_or_default();
        let mut charges = Vec::new();
        for row in 0..CHARGE_ROWS {
            let desc = val(&format!("lc[charges][{row}][description]"));
            if desc.trim().is_empty() {
                continue;
            }
            charges.push(json!({
                "description": desc,
                "charge_type": val(&format!("lc[charges][{row}][charge_type]")),
                "currency_code": val(&format!("lc[charges][{row}][currency_code]")),
                "amount": val(&format!("lc[charges][{row}][amount]")),
                "allocation_method": val(&format!("lc[charges][{row}][allocation_method]")),
            }));
        }
        let mut input = json!({
            "company_id": company_id(scope)?,
            "currency_code": val("lc[currency_code]"),
            "reference": val("lc[reference]"),
            "notes": val("lc[notes]"),
            "receipt_ids": receipt_ids,
            "charges": charges,
        });
        let eff = val("lc[effective_on]");
        if !eff.trim().is_empty() {
            input["effective_on"] = json!(eff);
        }
        match super::calls::submit(
            db,
            &self.core,
            scope,
            credential,
            "save_landed_cost",
            crate::agent::landed_costs::CREATE,
            input,
        )
        .await?
        {
            Ok(saved) => {
                let id = saved.number("id")?;
                let num = saved.number("landed_cost_number")?;
                self.form.clear();
                self.selected_receipts.clear();
                self.creating = false;
                self.redirect = Some((
                    format!("{LANDED_COSTS_PATH}/{id}"),
                    format!("Landed cost {num} saved as a draft."),
                ));
            }
            Err(message) => {
                self.form = form;
                self.creating = true;
                self.flash.error(message);
            }
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let actions = if self.can_manage {
            render(&Button {
                id: "open-landed-cost",
                variant: ButtonVariant::Primary,
                button_type: "button",
                event: "open_landed_cost",
                body: Html::text("New landed cost"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let val = |k: &str| self.form.get(k).cloned().unwrap_or_default();
        let header_fields = vec![
            Field::in_form("lc", "currency_code")
                .label("Allocation currency")
                .required()
                .attr("maxlength", "3")
                .value(val("lc[currency_code]")),
            Field::in_form("lc", "effective_on")
                .label("Effective on")
                .kind(InputKind::Date)
                .value(val("lc[effective_on]")),
            Field::in_form("lc", "reference")
                .label("Freight bill reference")
                .attr("maxlength", "100")
                .value(val("lc[reference]")),
        ];
        let notes = Field::in_form("lc", "notes")
            .label("Notes")
            .kind(InputKind::Textarea)
            .value(val("lc[notes]"));
        let receipts = if self.eligible_receipts.is_empty() {
            Html::EMPTY
        } else {
            let options = self
                .eligible_receipts
                .iter()
                .map(|r| {
                    let date = super::format_date(&self.display, &r.received_on);
                    let label = match r.currency_code.as_deref().filter(|c| !c.is_empty()) {
                        Some(curr) => {
                            format!(
                                "GR #{} (PO #{}, {date} {curr})",
                                r.receipt_number, r.order_number
                            )
                        }
                        None => {
                            format!("GR #{} (PO #{}, {date})", r.receipt_number, r.order_number)
                        }
                    };
                    Choice::new(label, r.id.to_string())
                })
                .collect();
            let values = self
                .eligible_receipts
                .iter()
                .filter(|r| self.selected_receipts.contains(&r.id))
                .map(|r| r.id.to_string())
                .collect();
            render(
                &MultiSelect::new("lc-receipts", "receipt_ids[]")
                    .label("Posted goods receipts to allocate onto")
                    .placeholder("Choose posted goods receipts…")
                    .selection_label(":count receipt selected|:count receipts selected")
                    .wrap_chips()
                    .options(options)
                    .values(values),
            )?
        };
        let charge_rows = (0..CHARGE_ROWS)
            .map(|row| {
                let name = |f: &str| format!("lc[charges][{row}][{f}]");
                let method_val = {
                    let v = val(&name("allocation_method"));
                    if v.is_empty() {
                        "value".to_owned()
                    } else {
                        v
                    }
                };
                [
                    Field::named(name("description"))
                        .id(format!("lc-charge-{row}-description"))
                        .aria_label(format!("Charge {} description", row + 1))
                        .value(val(&name("description")))
                        .wrapper_class("w-full"),
                    Field::named(name("charge_type"))
                        .id(format!("lc-charge-{row}-type"))
                        .aria_label(format!("Charge {} type", row + 1))
                        .value(val(&name("charge_type")))
                        .wrapper_class("w-28"),
                    Field::named(name("currency_code"))
                        .id(format!("lc-charge-{row}-currency"))
                        .aria_label(format!("Charge {} currency", row + 1))
                        .attr("maxlength", "3")
                        .value(val(&name("currency_code")))
                        .wrapper_class("w-20"),
                    Field::named(name("amount"))
                        .id(format!("lc-charge-{row}-amount"))
                        .aria_label(format!("Charge {} amount", row + 1))
                        .attr("inputmode", "decimal")
                        .value(val(&name("amount")))
                        .wrapper_class("w-28"),
                    Field::named(name("allocation_method"))
                        .id(format!("lc-charge-{row}-method"))
                        .kind(InputKind::Select)
                        .aria_label(format!("Charge {} method", row + 1))
                        .options(vec![
                            Choice::new("By value", "value"),
                            Choice::new("By quantity", "quantity"),
                            Choice::new("By weight", "weight"),
                        ])
                        .value(method_val)
                        .wrapper_class("w-32"),
                ]
            })
            .collect();

        View {
            flash: self.flash.map(),
            actions,
            creating: self.creating && self.can_manage,
            header_fields,
            notes,
            receipts,
            charge_rows,
            tabs: self.tabs()?,
            table: self.table()?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn tabs(&self) -> Result<Html> {
        let hrefs: Vec<String> = TABS
            .iter()
            .map(|tab| {
                params::address(
                    LANDED_COSTS_PATH,
                    &HashMap::from([("status".to_owned(), (*tab).to_owned())]),
                )
            })
            .collect();
        let ids: Vec<String> = TABS.iter().map(|t| format!("lc-tab-{t}")).collect();
        let tabs = TABS
            .iter()
            .zip(&hrefs)
            .zip(&ids)
            .map(|((tab, href), id)| {
                let title = if *tab == "all" {
                    "All".to_owned()
                } else {
                    label(tab)
                };
                Tab {
                    id,
                    ..Tab::patch(href, &title, self.tab() == *tab)
                }
            })
            .collect();
        render(&Tabs {
            id: "landed-cost-tabs",
            label: "Landed cost statuses",
            class: "mt-5",
            tabs,
        })
    }

    fn table(&self) -> Result<Html> {
        let mut items: Vec<&LandedCost> = self.items.iter().collect();
        sort(&mut items, &self.list, |a, b, c| match c {
            "kind" => a.kind.as_str().cmp(b.kind.as_str()),
            "effective_on" => a.effective_on.cmp(&b.effective_on),
            "currency" => a.currency_code.cmp(&b.currency_code),
            "charges" => a.charges.len().cmp(&b.charges.len()),
            "total" => {
                let ta = (a.status == LandedCostStatus::Posted).then(|| a.total_allocated());
                let tb = (b.status == LandedCostStatus::Posted).then(|| b.total_allocated());
                ta.cmp(&tb)
            }
            "status" => a.status.as_str().cmp(b.status.as_str()),
            _ => a.landed_cost_number.cmp(&b.landed_cost_number),
        });
        let mut rows = Vec::with_capacity(items.len());
        for lc in items {
            let href = format!("{LANDED_COSTS_PATH}/{}", lc.id);
            let id_str = lc.id.to_string();
            let link = render(&RecordLink {
                workspace: self.framed,
                kind: crate::MODULE,
                record_id: &id_str,
                href: &href,
                class: "text-link hover:underline",
                body: Html::text(&format!("LC #{}", lc.landed_cost_number)),
            })?;
            let kind_text = match lc.kind {
                LandedCostKind::Allocation => "Allocation",
                LandedCostKind::Reversal => "Reversal",
            };
            let badge_kind = match lc.status {
                LandedCostStatus::Draft => BadgeKind::Neutral,
                LandedCostStatus::Posted => BadgeKind::Success,
                LandedCostStatus::Cancelled => BadgeKind::Danger,
            };
            let total_text = if lc.status == LandedCostStatus::Posted {
                format!(
                    "{} {}",
                    lc.currency_code,
                    bilibi_locale::money(lc.total_allocated(), lc.minor_units)
                )
            } else {
                "—".into()
            };
            rows.push(
                FlexRow::new(id_str)
                    .slot("number", link)
                    .slot("kind", Html::text(kind_text))
                    .cell(
                        "effective_on",
                        super::date_cell(&self.display, Some(lc.effective_on.as_str())),
                    )
                    .slot("currency", Html::text(&lc.currency_code))
                    .slot("charges", Html::text(&lc.charges.len().to_string()))
                    .slot("total", Html::text(&total_text))
                    .slot(
                        "status",
                        render(&Badge::status(badge_kind, &label(lc.status.as_str())))?,
                    ),
            );
        }
        Table {
            id: "landed-costs-table",
            caption: "Landed costs",
            event: "landed_costs_grid",
            columns: &self.columns,
            list: &self.list,
        }
        .render(
            rows,
            EmptyState::missing(
                "No landed costs yet",
                "Create a landed cost to allocate freight, handling or other charges onto posted goods receipts.",
            ),
        )
    }
}

impl LiveState<Scope, Error> for LandedCosts {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Params(query) => {
                    self.list =
                        ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
                    if let Some(rid) = params::positive_id(query.get("receipt").map(String::as_str))
                    {
                        self.selected_receipts.insert(rid);
                        self.creating = true;
                    }
                }
                LiveInput::Event(payload) => match text(payload, "type") {
                    "clear-flash" => self.flash.clear(payload.get("key").and_then(Value::as_str)),
                    "open_landed_cost" => self.creating = true,
                    "close_landed_cost" => self.creating = false,
                    "save_landed_cost" => {
                        self.save(request.db, request.scope, request.credential, payload)
                            .await?;
                    }
                    "landed_costs_grid" => {
                        if let ColumnsOutcome::Sort(c) = self.columns.handle(
                            &params::string_values_checked(payload, params::FIELD_LIMIT)
                                .map_err(Error::refused)?,
                        ) {
                            self.list.next_sort(&c);
                        }
                    }
                    _ => return Err(Error::Invalid),
                },
                _ => {}
            }
            if let Some((path, message)) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(path),
                    flash: Some((bilibi_ui::StatusKind::Success, message)),
                    ..LiveBody::default()
                });
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self.list.to_params(),
                ..LiveBody::default()
            })
        })
    }
}
