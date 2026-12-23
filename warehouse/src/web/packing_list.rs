//! Packing list detail page (`/supply-chain/packing-lists/{id}`): facts,
//! packages & packed lot items tables, draft edit modal, complete packing
//! confirmation, cancel dialog and Print packing list PDF link.
use super::calls;
use super::lists::Grid;
use super::picking_forms::build_packing_header_fields;
use super::picking_view::render_packing_tables;
use super::record_actions::{
    render_cancel_dialog, render_record_actions, CancelDialogSpec, CancelDraft,
};
use super::{capabilities, or_none, packing_badge, picking_address, render, text, Core, Flash};
use crate::display_names::{CustomerNames, LocationNames};
use crate::picking_contributions::{PACKING_LISTS_PATH, PICKING_LIST_RECORD_KIND};
use crate::{PackingList, PACK, PICKING_MANAGE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, ButtonVariant, Cluster, ConfirmDialog, EmptyState, Fact, Facts,
    Field, FlashMap, Html, RecordLink,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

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
    Cancel(CancelDraft),
}

pub(super) struct PackingListPage {
    core: Arc<Core>,
    id: i64,
    packing: Option<PackingList>,
    customers: CustomerNames,
    locations: LocationNames,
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
            customers: CustomerNames::default(),
            locations: LocationNames::default(),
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

    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let caps = capabilities(db, scope).await?;
        self.can_manage = caps.contains(PICKING_MANAGE);
        self.can_pack = caps.contains(PACK);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.grants(db, scope).await?;
        {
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
        }

        self.packing = if self.id > 0 {
            or_none(
                self.core
                    .warehouse
                    .get_packing_list_in_tenant(db, scope, self.id)
                    .await,
            )?
        } else {
            None
        };
        if let Some(pk) = &self.packing {
            let cid = pk.company_id;
            let c_ref = [(
                pk.customer_kind.as_deref(),
                pk.customer_id,
                pk.customer_code.as_deref(),
            )];
            self.customers = self.core.resolve_customers(db, scope, &c_ref).await?;
            self.locations = self.core.resolve_locations(db, scope, &[cid]).await;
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
        } else {
            self.customers = CustomerNames::default();
            self.locations = LocationNames::default();
            self.editing = false;
            self.dialog = PendingDialog::None;
        }
        Ok(())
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
        let warehouse_name = self
            .locations
            .display(packing.company_id, &packing.warehouse_location_code);
        let customer_name = self
            .customers
            .display(
                packing.customer_kind.as_deref(),
                packing.customer_id,
                packing.customer_code.as_deref(),
            )
            .unwrap_or("—");
        let mut fact_items = vec![
            Fact {
                title: "Picking list",
                id: "fact-picking-list",
                value: pkl_link,
            },
            Fact {
                title: "Warehouse location",
                id: "fact-warehouse",
                value: Html::text(warehouse_name),
            },
            Fact {
                title: "Sales order",
                id: "fact-sales-order",
                value: Html::text(packing.sales_order_number.as_deref().unwrap_or("—")),
            },
            Fact {
                title: "Customer",
                id: "fact-customer",
                value: Html::text(customer_name),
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
            buttons.push(render(&Button {
                id: "cancel-packing-btn",
                button_type: "button",
                variant: ButtonVariant::Danger,
                event: "open_cancel",
                body: Html::text("Cancel packing list"),
                ..Button::default()
            })?);
        }
        let actions = render_record_actions(
            buttons,
            packing.status.is_terminal(),
            packing.status.as_str(),
            "packing list",
            "change packing lists",
        )?;

        let (packages_table, items_table, history_table) = render_packing_tables(
            &self.display,
            packing,
            &self.packages_grid,
            &self.items_grid,
            &self.history_grid,
        )?;

        let (edit_fields, edit_notes) =
            build_packing_header_fields("edit", "packing-edit", &self.edit_form);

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
                    detail: "Lock these packages and mark the packing list ready for dispatch?",
                    confirm: "Complete packing",
                    working: "Completing…",
                    confirm_event: "confirm_complete_packing",
                    cancel_event: "dismiss",
                })?
            }
            PendingDialog::Cancel(draft) => {
                let consequence = format!(
                    "Draft packing list PKG-{} will be cancelled.",
                    packing.packing_number
                );
                render_cancel_dialog(
                    CancelDialogSpec {
                        id: "cancel-packing-dialog",
                        form_id: "packing-cancel-form",
                        reason_id: "packing-cancel-reason",
                        consequence: &consequence,
                        detail: "Picked quantities reserved by this draft will be released. This cannot be undone.",
                        confirm: "Cancel packing list",
                        working: "Cancelling…",
                        confirm_event: "confirm_cancel_packing",
                        cancel_event: "dismiss",
                    },
                    draft,
                    self.flash.map(),
                )?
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
            "packages_grid" => self.packages_grid.event(payload)?,
            "items_grid" => self.items_grid.event(payload)?,
            "history_grid" => self.history_grid.event(payload)?,
            "clear-flash" | "dismiss_flash" => {
                self.flash.clear(
                    payload
                        .get("key")
                        .or_else(|| payload.get("kind"))
                        .and_then(Value::as_str),
                );
            }
            "dismiss" => {
                self.dialog = PendingDialog::None;
                self.flash = Flash::default();
            }
            "open_edit" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel packing lists");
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
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel packing lists");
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
                self.grants(db, scope).await?;
                if !self.can_pack {
                    self.flash.forbidden("complete packing lists");
                } else if let Some(pk) = &self.packing {
                    self.dialog = PendingDialog::Complete(pk.revision);
                }
            }
            "open_cancel" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel packing lists");
                } else if let Some(pk) = &self.packing {
                    if pk.status.can_cancel() {
                        self.flash = Flash::default();
                        self.dialog = PendingDialog::Cancel(CancelDraft::new(pk.revision));
                    }
                }
            }
            "confirm_complete_packing" => {
                self.grants(db, scope).await?;
                if !self.can_pack {
                    self.flash.forbidden("complete packing lists");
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
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel packing lists");
                } else if let (Some(pk), PendingDialog::Cancel(draft)) =
                    (self.packing.clone(), &mut self.dialog)
                {
                    let submitted = text(payload, "reason");
                    let Some(reason) = draft.validate(submitted) else {
                        return Ok(());
                    };
                    let input = json!({
                        "company_id": pk.company_id,
                        "id": pk.id,
                        "expected_revision": draft.revision,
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
                        Ok(_) => {
                            self.dialog = PendingDialog::None;
                            self.flash.success("Packing list cancelled.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for PackingListPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.packages_grid.params(values)?;
                    self.items_grid.params(values)?;
                    self.history_grid.params(values)?;
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?;
                }
            }
            self.load(request.db, request.scope).await?;
            let html = self.render()?;
            let mut query = self.packages_grid.list.to_params();
            query.extend(self.items_grid.list.to_params());
            query.extend(self.history_grid.list.to_params());
            Ok(LiveBody {
                html,
                query,
                rows: self.packing.as_ref().map_or(0, |p| p.packages.len()),
                ..LiveBody::default()
            })
        })
    }
}
