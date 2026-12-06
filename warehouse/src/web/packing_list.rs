//! Packing list detail page (`/supply-chain/packing-lists/{id}`): facts,
//! packages & packed lot items tables, draft edit modal, complete packing
//! confirmation, cancel dialog and Print packing list PDF link.
use super::calls;
use super::lists::Grid;
use super::{capabilities, label, packing_badge, picking_address, render, text, Core, Flash};
use crate::picking_contributions::{PACKING_LISTS_PATH, PICKING_LIST_RECORD_KIND};
use crate::{PackingList, PackingPackage, PACK, PICKING_MANAGE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision, Rendered};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, ButtonVariant, Cluster, ConfirmDialog, EmptyState, Fact, Facts,
    Field, FlashMap, FlexRow, Html, InputKind, RecordLink,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::SystemTime};

const DENIED_MANAGE: &str = "You do not have permission to edit or cancel packing lists.";
const DENIED_PACK: &str = "You do not have permission to complete packing lists.";

#[derive(Template)]
#[template(path = "instant.html")]
struct Instant {
    id: String,
    value: Rendered,
}

#[derive(Template)]
#[template(path = "record_actions.html")]
struct Actions {
    buttons: Vec<Html>,
    forms: Vec<ActionForm>,
    final_note: Option<String>,
    forbidden_note: Option<&'static str>,
}

struct ActionForm {
    id: &'static str,
    action: Field,
    reason: Field,
    button: Html,
}

#[derive(Template)]
#[template(path = "packing_list.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    packing: Option<&'a PackingList>,
    status_line: Html,
    header_actions: Html,
    facts: Html,
    actions: Html,
    packages_table: Html,
    items_table: Html,
    history_table: Html,
    editing: bool,
    edit_fields: Vec<Field>,
    edit_notes: Field,
    dialog: Html,
    missing: Html,
}

#[derive(Clone, PartialEq, Eq)]
enum PendingDialog {
    None,
    Complete(i32),
    Cancel(String, i32),
}

pub(super) struct PackingListPage {
    core: Arc<Core>,
    id: i64,
    packing: Option<PackingList>,
    can_manage: bool,
    can_pack: bool,
    display: DisplayContext,
    packages_grid: Grid,
    items_grid: Grid,
    history_grid: Grid,
    editing: bool,
    edit_form: HashMap<String, String>,
    dialog: PendingDialog,
    flash: Flash,
}

impl PackingListPage {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let id = params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0);
        Ok(Self {
            core,
            id,
            packing: None,
            can_manage: false,
            can_pack: false,
            display: DisplayContext::anonymous(),
            packages_grid: Grid::new(
                "packing-packages-table",
                "packages_grid",
                "packages",
                &[
                    ("number", "Pkg #"),
                    ("type", "Type"),
                    ("weights", "Gross / Net"),
                    ("dimensions", "Dimensions"),
                    ("items", "Lines"),
                    ("notes", "Notes"),
                ],
                &["number", "items"],
                query,
            )?,
            items_grid: Grid::new(
                "packing-items-table",
                "items_grid",
                "items",
                &[
                    ("pkg", "Pkg #"),
                    ("item", "Item"),
                    ("lot", "Lot"),
                    ("qty", "Quantity"),
                    ("unit", "Unit"),
                ],
                &["pkg", "qty"],
                query,
            )?,
            history_grid: Grid::new(
                "packing-history-table",
                "history_grid",
                "history",
                &[("when", "When"), ("move", "Status"), ("reason", "Note")],
                &[],
                query,
            )?,
            editing: false,
            edit_form: HashMap::new(),
            dialog: PendingDialog::None,
            flash: Flash::default(),
        })
    }

    pub(super) fn title(&self) -> String {
        match &self.packing {
            Some(p) => format!("Packing list PKG-{}", p.packing_number),
            None => "Packing list".into(),
        }
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let caps = capabilities(db, scope).await?;
        self.can_manage = caps.contains(PICKING_MANAGE);
        self.can_pack = caps.contains(PACK);
        let client = db.get().await?;
        let locale = self
            .core
            .locales
            .resolve(&**client, scope, None)
            .await?
            .locale;
        self.display = self
            .core
            .display
            .display(&**client, scope, None, locale)
            .await?;

        self.packing = if self.id > 0 {
            self.core
                .warehouse
                .get_packing_list_in_tenant(db, scope, self.id)
                .await?
        } else {
            None
        };
        if let Some(pk) = &self.packing {
            self.packages_grid
                .columns
                .load(&pk.packages, |p| p.id.to_string());
            let all_lines: Vec<i64> = pk
                .packages
                .iter()
                .flat_map(|p| p.lines.iter().map(|l| l.id))
                .collect();
            self.items_grid
                .columns
                .load(&all_lines, |id| id.to_string());
            self.history_grid
                .columns
                .load(&pk.events, |e| e.id.to_string());
        }
        Ok(())
    }

    fn instant(&self, id: impl Into<String>, at: SystemTime) -> Result<Html> {
        let ts = jiff::Timestamp::try_from(at).map_err(|_| Error::Internal)?;
        render(&Instant {
            id: id.into(),
            value: self.display.render(ts, Format::DateTime, Precision::Second),
        })
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = render(&BackLink {
            href: PACKING_LISTS_PATH,
            title: "Back to packing lists",
            ..BackLink::default()
        })?;
        let missing = render(&EmptyState::missing(
            "Packing list not found",
            "This packing list does not exist or you do not have access to its company.",
        ))?;
        let Some(packing) = &self.packing else {
            return View {
                flash: self.flash.map(),
                packing: None,
                status_line: Html::EMPTY,
                header_actions: back,
                facts: Html::EMPTY,
                actions: Html::EMPTY,
                packages_table: Html::EMPTY,
                items_table: Html::EMPTY,
                history_table: Html::EMPTY,
                editing: false,
                edit_fields: Vec::new(),
                edit_notes: Field::named("notes"),
                dialog: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };

        let status_line = packing_badge(packing.status)?;
        let pdf_href = format!("/supply-chain/packing-lists/{}/pdf", packing.id);
        let header_actions = render(&Cluster {
            parts: vec![
                render(&Button {
                    id: "print-packing-pdf",
                    href: &pdf_href,
                    body: Html::text("Print packing list"),
                    ..Button::default()
                })?,
                back,
            ],
        })?;

        let pkl_link = render(&RecordLink {
            workspace: false,
            kind: PICKING_LIST_RECORD_KIND,
            record_id: &packing.picking_list_id.to_string(),
            href: &picking_address(packing.picking_list_id),
            class: "text-link hover:underline",
            body: Html::text(&format!("PKL-{}", packing.picking_number)),
        })?;
        let mut fact_items = vec![
            Fact {
                title: "Picking list",
                id: "fact-picking-list",
                value: pkl_link,
            },
            Fact {
                title: "Warehouse location",
                id: "fact-warehouse",
                value: Html::text(&packing.warehouse_location_code),
            },
            Fact {
                title: "Sales order",
                id: "fact-sales-order",
                value: Html::text(packing.sales_order_number.as_deref().unwrap_or("—")),
            },
            Fact {
                title: "Customer",
                id: "fact-customer",
                value: Html::text(packing.customer_code.as_deref().unwrap_or("—")),
            },
            Fact {
                title: "Ship to",
                id: "fact-ship-to",
                value: Html::text(packing.ship_to.as_deref().unwrap_or("—")),
            },
            Fact {
                title: "Reference",
                id: "fact-reference",
                value: Html::text(packing.reference.as_deref().unwrap_or("—")),
            },
            Fact {
                title: "Notes",
                id: "fact-notes",
                value: Html::text(packing.notes.as_deref().unwrap_or("—")),
            },
        ];
        if let Some(reason) = &packing.cancel_reason {
            fact_items.push(Fact {
                title: "Cancellation reason",
                id: "fact-cancel-reason",
                value: Html::text(reason),
            });
        }
        let facts = render(&Facts {
            id: "packing-list-facts",
            items: fact_items,
        })?;

        let mut buttons = Vec::new();
        let mut forms = Vec::new();
        if self.can_manage && packing.status.can_edit() {
            buttons.push(render(&Button {
                id: "edit-packing-list",
                button_type: "button",
                event: "open_edit",
                body: Html::text("Edit draft"),
                ..Button::default()
            })?);
        }
        if self.can_pack && packing.status.can_complete() {
            buttons.push(render(&Button {
                id: "complete-packing-btn",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "open_complete",
                body: Html::text("Complete packing"),
                ..Button::default()
            })?);
        }
        if self.can_manage && packing.status.can_cancel() {
            forms.push(ActionForm {
                id: "packing-cancel-form",
                action: Field::named("action")
                    .kind(InputKind::Hidden)
                    .value("cancel"),
                reason: Field::named("reason")
                    .id("packing-cancel-reason")
                    .label("Cancel reason")
                    .required()
                    .wrapper_class("mb-0"),
                button: render(&Button {
                    id: "cancel-packing-btn",
                    button_type: "submit",
                    variant: ButtonVariant::Danger,
                    body: Html::text("Cancel packing list"),
                    ..Button::default()
                })?,
            });
        }
        let final_note = packing.status.is_terminal().then(|| {
            format!(
                "This packing list is {} and takes no further action.",
                label(packing.status.as_str()).to_lowercase()
            )
        });
        let forbidden_note =
            (!packing.status.is_terminal() && buttons.is_empty() && forms.is_empty())
                .then_some("You do not have permission to change packing lists.");
        let actions = render(&Actions {
            buttons,
            forms,
            final_note,
            forbidden_note,
        })?;

        let pkg_rows: Vec<FlexRow> = packing
            .packages
            .iter()
            .map(|p| {
                FlexRow::new(p.id.to_string())
                    .slot("number", Html::text(&p.package_number.to_string()))
                    .slot("type", Html::text(&p.package_type))
                    .slot("weights", Html::text(&format_weights(p)))
                    .slot("dimensions", Html::text(&format_dimensions(p)))
                    .slot("items", Html::text(&p.lines.len().to_string()))
                    .slot("notes", Html::text(p.notes.as_deref().unwrap_or("—")))
            })
            .collect();
        let packages_table = self.packages_grid.table(
            "Packages",
            pkg_rows,
            EmptyState::missing("No packages", "This packing list has no packages."),
        )?;

        let mut item_rows = Vec::new();
        for pkg in &packing.packages {
            for line in &pkg.lines {
                let item = match line.description.as_deref() {
                    Some(d) if !d.is_empty() => format!("{} — {d}", line.item_ref),
                    _ => line.item_ref.clone(),
                };
                item_rows.push(
                    FlexRow::new(line.id.to_string())
                        .slot("pkg", Html::text(&pkg.package_number.to_string()))
                        .slot("item", Html::text(&item))
                        .slot("lot", Html::text(line.lot_code.as_deref().unwrap_or("—")))
                        .slot("qty", Html::text(&line.quantity.to_string()))
                        .slot("unit", Html::text(&line.unit)),
                );
            }
        }
        let items_table = self.items_grid.table(
            "Packed items",
            item_rows,
            EmptyState::missing("No packed items", "Packed lot items appear here."),
        )?;

        let hist_rows = packing
            .events
            .iter()
            .map(|e| {
                let transition = match e.from_status {
                    Some(from) => {
                        format!("{} → {}", label(from.as_str()), label(e.to_status.as_str()))
                    }
                    None => label(e.to_status.as_str()),
                };
                Ok(FlexRow::new(e.id.to_string())
                    .slot(
                        "when",
                        self.instant(format!("packing-event-{}", e.id), e.occurred_at)?,
                    )
                    .slot("move", Html::text(&transition))
                    .slot("reason", Html::text(e.reason.as_deref().unwrap_or("—"))))
            })
            .collect::<Result<Vec<_>>>()?;
        let history_table = self.history_grid.table(
            "History",
            hist_rows,
            EmptyState::missing("No history", "Status changes appear here."),
        )?;

        let edit_fields = vec![
            Field::in_form("edit", "ship_to")
                .id("packing-edit-ship-to")
                .label("Ship-to address")
                .value(self.edit_form.get("ship_to").cloned().unwrap_or_default()),
            Field::in_form("edit", "reference")
                .id("packing-edit-reference")
                .label("Reference")
                .value(self.edit_form.get("reference").cloned().unwrap_or_default()),
        ];
        let edit_notes = Field::in_form("edit", "notes")
            .id("packing-edit-notes")
            .label("Notes")
            .kind(InputKind::Textarea)
            .value(self.edit_form.get("notes").cloned().unwrap_or_default());

        let dialog = match &self.dialog {
            PendingDialog::None => Html::EMPTY,
            PendingDialog::Complete(_) => {
                let consequence = format!(
                    "Packing list PKG-{} will be completed.",
                    packing.packing_number
                );
                render(&ConfirmDialog {
                    id: "complete-packing-dialog",
                    consequence: &consequence,
                    detail: "Packages become immutable and a packing_completed event is emitted for downstream delivery.",
                    confirm: "Complete packing",
                    working: "Completing…",
                    confirm_event: "confirm_complete_packing",
                    cancel_event: "dismiss",
                })?
            }
            PendingDialog::Cancel(_, _) => {
                let consequence = format!(
                    "Draft packing list PKG-{} will be cancelled.",
                    packing.packing_number
                );
                render(&ConfirmDialog {
                    id: "cancel-packing-dialog",
                    consequence: &consequence,
                    detail: "Picked quantities reserved by this draft will be released. This cannot be undone.",
                    confirm: "Cancel packing list",
                    working: "Cancelling…",
                    confirm_event: "confirm_cancel_packing",
                    cancel_event: "dismiss",
                })?
            }
        };

        View {
            flash: self.flash.map(),
            packing: Some(packing),
            status_line,
            header_actions,
            facts,
            actions,
            packages_table,
            items_table,
            history_table,
            editing: self.editing,
            edit_fields,
            edit_notes,
            dialog,
            missing,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type") {
            "clear-flash" | "dismiss_flash" => {
                self.flash.clear(
                    payload
                        .get("key")
                        .or_else(|| payload.get("kind"))
                        .and_then(Value::as_str),
                );
            }
            "dismiss" => self.dialog = PendingDialog::None,
            "open_edit" => {
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(pk) = &self.packing {
                    self.editing = true;
                    self.edit_form.clear();
                    self.edit_form
                        .insert("ship_to".into(), pk.ship_to.clone().unwrap_or_default());
                    self.edit_form
                        .insert("reference".into(), pk.reference.clone().unwrap_or_default());
                    self.edit_form
                        .insert("notes".into(), pk.notes.clone().unwrap_or_default());
                }
            }
            "close_edit" => self.editing = false,
            "edit_form" => {
                if let Ok(values) =
                    params::form_values_checked(payload, "edit", params::FIELD_LIMIT)
                {
                    for key in ["ship_to", "reference", "notes"] {
                        if let Some(v) = values.get(key) {
                            self.edit_form.insert(key.into(), v.clone());
                        }
                    }
                }
            }
            "update_packing_list" => {
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(pk) = self.packing.clone() {
                    if let Ok(values) =
                        params::form_values_checked(payload, "edit", params::FIELD_LIMIT)
                    {
                        for key in ["ship_to", "reference", "notes"] {
                            if let Some(v) = values.get(key) {
                                self.edit_form.insert(key.into(), v.clone());
                            }
                        }
                    }
                    let input = json!({
                        "company_id": pk.company_id,
                        "id": pk.id,
                        "expected_revision": pk.revision,
                        "ship_to": self.edit_form.get("ship_to").cloned().unwrap_or_default(),
                        "reference": self.edit_form.get("reference").cloned().unwrap_or_default(),
                        "notes": self.edit_form.get("notes").cloned().unwrap_or_default(),
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "update_packing_list",
                        crate::agent::PACKING_UPDATE,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => {
                            self.editing = false;
                            self.flash.success("Packing list updated.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "open_complete" => {
                if !self.can_pack {
                    self.flash.error(DENIED_PACK);
                } else if let Some(pk) = &self.packing {
                    self.dialog = PendingDialog::Complete(pk.revision);
                }
            }
            "transition" => {
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(pk) = &self.packing {
                    let reason = text(payload, "reason").trim().to_owned();
                    if reason.is_empty() {
                        self.flash.error("Enter a cancellation reason.");
                    } else {
                        self.dialog = PendingDialog::Cancel(reason, pk.revision);
                    }
                }
            }
            "confirm_complete_packing" => {
                if !self.can_pack {
                    self.flash.error(DENIED_PACK);
                } else if let (Some(pk), PendingDialog::Complete(rev)) =
                    (self.packing.clone(), self.dialog.clone())
                {
                    self.dialog = PendingDialog::None;
                    let input = json!({
                        "company_id": pk.company_id,
                        "id": pk.id,
                        "expected_revision": rev,
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "confirm_complete_packing",
                        crate::agent::PACKING_COMPLETE,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => self.flash.success("Packing list completed."),
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "confirm_cancel_packing" => {
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let (Some(pk), PendingDialog::Cancel(reason, rev)) =
                    (self.packing.clone(), self.dialog.clone())
                {
                    self.dialog = PendingDialog::None;
                    let input = json!({
                        "company_id": pk.company_id,
                        "id": pk.id,
                        "expected_revision": rev,
                        "reason": reason,
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "confirm_cancel_packing",
                        crate::agent::PACKING_CANCEL,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => self.flash.success("Packing list cancelled."),
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn format_weights(pkg: &PackingPackage) -> String {
    let Some(unit) = pkg.weight_unit.as_deref() else {
        return "—".into();
    };
    match (pkg.gross_weight, pkg.net_weight) {
        (Some(g), Some(n)) => format!("{g} / {n} {unit}"),
        (Some(g), None) => format!("{g} gross {unit}"),
        (None, Some(n)) => format!("{n} net {unit}"),
        (None, None) => "—".into(),
    }
}

fn format_dimensions(pkg: &PackingPackage) -> String {
    let Some(unit) = pkg.dimension_unit.as_deref() else {
        return "—".into();
    };
    let parts: Vec<String> = [pkg.length, pkg.width, pkg.height]
        .into_iter()
        .flatten()
        .map(|d| d.to_string())
        .collect();
    if parts.is_empty() {
        "—".into()
    } else {
        format!("{} {unit}", parts.join(" × "))
    }
}

impl LiveState<Scope, Error> for PackingListPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh | LiveInput::Params(_) => {}
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?;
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
