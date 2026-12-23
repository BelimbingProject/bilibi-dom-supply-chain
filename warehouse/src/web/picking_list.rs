//! Picking list detail page (`/supply-chain/picking-lists/{id}`): facts,
//! sequenced pick lines, confirm pick modal (with lot allocations & short pick),
//! create packing list modal, draft editor and cancel confirmation dialog.
use super::calls;
use super::lists::Grid;
use super::picking_forms::{
    build_confirm_pick_rows, build_pack_rows, build_packing_header_fields, build_pick_line_rows,
    build_picking_header_fields, confirm_pick_payload, create_packing_payload, picking_lines_json,
    read_confirm_pick_form, read_pack_form, read_picking_draft_form, ConfirmPickRowView,
    DraftConfirmPickRow, DraftPackRow, DraftPickLine, DraftPickLineRow, PackRowView,
};
use super::picking_view::{
    cancel_action_form, render_detail_tables, render_picking_facts, render_record_actions,
};
use super::{capabilities, or_none, packing_address, picking_badge, render, text, Core, Flash};
use crate::picking_contributions::PICKING_LISTS_PATH;
use crate::{PackingList, PackingListQuery, PickingList, PickingStatus, PICK, PICKING_MANAGE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, ButtonVariant, Cluster, ConfirmDialog, EmptyState, Field, FlashMap,
    Html, StatusKind,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

const DENIED_MANAGE: &str = "You do not have permission to edit or cancel picking lists.";
const DENIED_PICK: &str = "You do not have permission to confirm picks.";

#[derive(Template)]
#[template(path = "picking_list.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    list: Option<&'a PickingList>,
    status_line: Html,
    header_actions: Html,
    facts: Html,
    actions: Html,
    lines_table: Html,
    allocations_table: Html,
    packings_table: Html,
    history_table: Html,
    editing: bool,
    edit_fields: Vec<Field>,
    edit_notes: Field,
    edit_lines: Vec<DraftPickLineRow>,
    picking: bool,
    pick_rows: Vec<ConfirmPickRowView>,
    packing: bool,
    pack_header_fields: Vec<Field>,
    pack_notes: Field,
    pack_rows: Vec<PackRowView>,
    dialog: Html,
    missing: Html,
}

pub(super) struct PickingListPage {
    core: Arc<Core>,
    id: i64,
    list: Option<PickingList>,
    packings: Vec<PackingList>,
    can_manage: bool,
    can_pick: bool,
    display: DisplayContext,
    lines_grid: Grid,
    allocs_grid: Grid,
    packings_grid: Grid,
    history_grid: Grid,
    editing: bool,
    edit_form: HashMap<String, String>,
    edit_lines: Vec<DraftPickLine>,
    picking: bool,
    pick_rows: Vec<DraftConfirmPickRow>,
    packing: bool,
    pack_form: HashMap<String, String>,
    pack_rows: Vec<DraftPackRow>,
    pending_cancel: Option<(String, i32)>,
    flash: Flash,
    redirect: Option<(String, String)>,
}

impl PickingListPage {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let id = params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0);
        Ok(Self {
            core,
            id,
            list: None,
            packings: Vec::new(),
            can_manage: false,
            can_pick: false,
            display: DisplayContext::anonymous(),
            lines_grid: Grid::new(
                "picking-lines-table",
                "lines_grid",
                "lines",
                &[
                    ("seq", "Seq"),
                    ("bin", "Bin"),
                    ("item", "Item"),
                    ("unit", "Unit"),
                    ("requested", "Requested"),
                    ("picked", "Picked"),
                    ("short", "Short"),
                    ("remaining", "Remaining"),
                    ("short_reason", "Short reason"),
                ],
                &["seq", "requested", "picked", "short", "remaining"],
                query,
            )?,
            allocs_grid: Grid::new(
                "picking-allocs-table",
                "allocs_grid",
                "allocs",
                &[
                    ("pick", "Pick #"),
                    ("item", "Item"),
                    ("lot", "Lot"),
                    ("picked", "Picked"),
                    ("packed", "Packed"),
                    ("unpacked", "Unpacked"),
                ],
                &["pick", "picked", "packed", "unpacked"],
                query,
            )?,
            packings_grid: Grid::new(
                "picking-packings-table",
                "packings_grid",
                "packings",
                &[
                    ("number", "Packing list"),
                    ("packages", "Packages"),
                    ("status", "Status"),
                ],
                &["packages"],
                query,
            )?,
            history_grid: Grid::new(
                "picking-history-table",
                "history_grid",
                "history",
                &[("when", "When"), ("move", "Status"), ("reason", "Note")],
                &[],
                query,
            )?,
            editing: false,
            edit_form: HashMap::new(),
            edit_lines: Vec::new(),
            picking: false,
            pick_rows: Vec::new(),
            packing: false,
            pack_form: HashMap::new(),
            pack_rows: Vec::new(),
            pending_cancel: None,
            flash: Flash::default(),
            redirect: None,
        })
    }

    pub(super) fn title(&self) -> String {
        match &self.list {
            Some(l) => format!("Picking list PKL-{}", l.picking_number),
            None => "Picking list".into(),
        }
    }

    async fn grants(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let caps = capabilities(db, scope).await?;
        self.can_manage = caps.contains(PICKING_MANAGE);
        self.can_pick = caps.contains(PICK);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.grants(db, scope).await?;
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

        self.list = if self.id > 0 {
            or_none(
                self.core
                    .warehouse
                    .get_picking_list_in_tenant(db, scope, self.id)
                    .await,
            )?
        } else {
            None
        };
        if let Some(list) = &self.list {
            self.packings = self
                .core
                .warehouse
                .list_packing_lists(
                    db,
                    scope,
                    list.company_id,
                    PackingListQuery {
                        status: None,
                        picking_list_id: Some(list.id),
                        limit: crate::MAX_LIMIT,
                    },
                )
                .await?;
            self.lines_grid
                .columns
                .load(&list.lines, |l| l.id.to_string());
            self.allocs_grid
                .columns
                .load(&list.allocations, |a| a.id.to_string());
            self.packings_grid
                .columns
                .load(&self.packings, |p| p.id.to_string());
            self.history_grid
                .columns
                .load(&list.events, |e| e.id.to_string());
        } else {
            self.packings.clear();
            self.editing = false;
            self.picking = false;
            self.packing = false;
            self.pending_cancel = None;
        }
        Ok(())
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = render(&BackLink {
            href: PICKING_LISTS_PATH,
            title: "Back to picking lists",
            ..BackLink::default()
        })?;
        let missing = render(&EmptyState::missing(
            "Picking list not found",
            "This picking list does not exist or you do not have access to its company.",
        ))?;
        let Some(list) = &self.list else {
            return View {
                flash: self.flash.map(),
                list: None,
                status_line: Html::EMPTY,
                header_actions: back,
                facts: Html::EMPTY,
                actions: Html::EMPTY,
                lines_table: Html::EMPTY,
                allocations_table: Html::EMPTY,
                packings_table: Html::EMPTY,
                history_table: Html::EMPTY,
                editing: false,
                edit_fields: Vec::new(),
                edit_notes: Field::named("notes"),
                edit_lines: Vec::new(),
                picking: false,
                pick_rows: Vec::new(),
                packing: false,
                pack_header_fields: Vec::new(),
                pack_notes: Field::named("notes"),
                pack_rows: Vec::new(),
                dialog: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };

        let status_line = picking_badge(list.status)?;
        let pdf_href = format!("/supply-chain/picking-lists/{}/pdf", list.id);
        let header_actions = render(&Cluster {
            parts: vec![
                render(&Button {
                    id: "print-picking-pdf",
                    href: &pdf_href,
                    body: Html::text("Print picking list"),
                    ..Button::default()
                })?,
                back,
            ],
        })?;
        let facts = render_picking_facts(list)?;

        let mut buttons = Vec::new();
        let mut forms = Vec::new();
        if self.can_manage && list.status == PickingStatus::Draft {
            buttons.push(render(&Button {
                id: "edit-picking-list",
                button_type: "button",
                event: "open_edit",
                body: Html::text("Edit draft"),
                ..Button::default()
            })?);
        }
        let has_remaining = list
            .lines
            .iter()
            .any(|l| l.remaining_quantity() > Decimal::ZERO);
        if self.can_pick && list.status.can_pick() && has_remaining {
            buttons.push(render(&Button {
                id: "confirm-pick-btn",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "open_pick",
                body: Html::text("Confirm pick"),
                ..Button::default()
            })?);
        }
        let has_unpacked = list
            .allocations
            .iter()
            .any(|a| a.unpacked_quantity() > Decimal::ZERO);
        if self.can_manage && list.status.can_pack() && has_unpacked {
            buttons.push(render(&Button {
                id: "create-packing-btn",
                button_type: "button",
                variant: if has_remaining {
                    ButtonVariant::default()
                } else {
                    ButtonVariant::Primary
                },
                event: "open_pack",
                body: Html::text("Create packing list"),
                ..Button::default()
            })?);
        }
        if self.can_manage && list.status.can_cancel() {
            forms.push(cancel_action_form(
                "picking-cancel-form",
                "picking-cancel-reason",
                "cancel-picking-btn",
                "Cancel picking list",
            )?);
        }
        let actions = render_record_actions(
            buttons,
            forms,
            list.status.is_terminal(),
            list.status.as_str(),
            "picking list",
            "You do not have permission to change picking lists.",
        )?;

        let (lines_table, allocations_table, packings_table, history_table) = render_detail_tables(
            &self.display,
            list,
            &self.packings,
            &self.lines_grid,
            &self.allocs_grid,
            &self.packings_grid,
            &self.history_grid,
        )?;

        let (edit_fields, edit_notes) =
            build_picking_header_fields("edit", "pick-edit", &self.edit_form, false);
        let (pack_header_fields, pack_notes) =
            build_packing_header_fields("pack", "pack", &self.pack_form);

        let dialog = if self.pending_cancel.is_some() {
            let consequence = format!(
                "Picking list PKL-{} will be cancelled.",
                list.picking_number
            );
            render(&ConfirmDialog {
                id: "cancel-picking-dialog",
                consequence: &consequence,
                detail: "It keeps its number and history and can no longer be picked. This cannot be undone.",
                confirm: "Cancel picking list",
                working: "Cancelling…",
                confirm_event: "confirm_cancel_picking",
                cancel_event: "dismiss",
            })?
        } else {
            Html::EMPTY
        };

        View {
            flash: self.flash.map(),
            list: Some(list),
            status_line,
            header_actions,
            facts,
            actions,
            lines_table,
            allocations_table,
            packings_table,
            history_table,
            editing: self.editing,
            edit_fields,
            edit_notes,
            edit_lines: build_pick_line_rows("edit", "pick-edit", &self.edit_lines),
            picking: self.picking,
            pick_rows: build_confirm_pick_rows(list, &self.pick_rows),
            packing: self.packing,
            pack_header_fields,
            pack_notes,
            pack_rows: build_pack_rows(&list.allocations, &self.pack_rows),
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
            "lines_grid" => self.lines_grid.event(payload)?,
            "allocs_grid" => self.allocs_grid.event(payload)?,
            "packings_grid" => self.packings_grid.event(payload)?,
            "history_grid" => self.history_grid.event(payload)?,
            "clear-flash" | "dismiss_flash" => {
                self.flash.clear(
                    payload
                        .get("key")
                        .or_else(|| payload.get("kind"))
                        .and_then(Value::as_str),
                );
            }
            "dismiss" => self.pending_cancel = None,
            "open_edit" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(list) = &self.list {
                    self.editing = true;
                    self.edit_form.clear();
                    self.edit_form.insert(
                        "warehouse_location_code".into(),
                        list.warehouse_location_code.clone(),
                    );
                    self.edit_form.insert(
                        "reference".into(),
                        list.reference.clone().unwrap_or_default(),
                    );
                    self.edit_form
                        .insert("notes".into(), list.notes.clone().unwrap_or_default());
                    self.edit_lines = list
                        .lines
                        .iter()
                        .map(|l| DraftPickLine {
                            source_order_line_number: l.source_order_line_number,
                            product_id: l.product_id,
                            item_ref: l.item_ref.clone(),
                            description: l.description.clone().unwrap_or_default(),
                            unit: l.unit.clone(),
                            bin_code: l.bin_code.clone().unwrap_or_default(),
                            pick_sequence: l.pick_sequence.to_string(),
                            quantity: l.requested_quantity.to_string(),
                        })
                        .collect();
                }
            }
            "close_edit" => self.editing = false,
            "edit_form" => {
                read_picking_draft_form(
                    payload,
                    "edit",
                    &mut self.edit_form,
                    &mut self.edit_lines,
                    None,
                );
            }
            "add_edit_line" => self.edit_lines.push(DraftPickLine::default()),
            "remove_edit_line" => {
                if let Ok(idx) = text(payload, "value").parse::<usize>() {
                    if self.edit_lines.len() > 1 && idx < self.edit_lines.len() {
                        self.edit_lines.remove(idx);
                    }
                }
            }
            "update_picking_list" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(list) = self.list.clone() {
                    read_picking_draft_form(
                        payload,
                        "edit",
                        &mut self.edit_form,
                        &mut self.edit_lines,
                        None,
                    );
                    let input = json!({
                        "company_id": list.company_id,
                        "id": list.id,
                        "expected_revision": list.revision,
                        "warehouse_location_code": self.edit_form.get("warehouse_location_code").cloned().unwrap_or_default(),
                        "reference": self.edit_form.get("reference").cloned().unwrap_or_default(),
                        "notes": self.edit_form.get("notes").cloned().unwrap_or_default(),
                        "lines": picking_lines_json(&self.edit_lines),
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "update_picking_list",
                        crate::agent::PICKING_UPDATE,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => {
                            self.editing = false;
                            self.flash.success("Picking list updated.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "open_pick" => {
                self.grants(db, scope).await?;
                if !self.can_pick {
                    self.flash.error(DENIED_PICK);
                } else if let Some(list) = &self.list {
                    self.picking = true;
                    self.pick_rows = list
                        .lines
                        .iter()
                        .filter(|l| l.remaining_quantity() > Decimal::ZERO)
                        .map(|l| DraftConfirmPickRow {
                            line_id: l.id.to_string(),
                            lot_code: String::new(),
                            quantity: l.remaining_quantity().to_string(),
                            short_quantity: String::new(),
                            short_reason: String::new(),
                        })
                        .collect();
                    if self.pick_rows.is_empty() {
                        self.pick_rows.push(DraftConfirmPickRow::default());
                    }
                }
            }
            "close_pick" => self.picking = false,
            "pick_form" => read_confirm_pick_form(payload, &mut self.pick_rows),
            "add_pick_row" => {
                let first_line = self
                    .list
                    .as_ref()
                    .and_then(|l| {
                        l.lines
                            .iter()
                            .find(|ln| ln.remaining_quantity() > Decimal::ZERO)
                            .map(|ln| ln.id.to_string())
                    })
                    .unwrap_or_default();
                self.pick_rows.push(DraftConfirmPickRow {
                    line_id: first_line,
                    ..Default::default()
                });
            }
            "remove_pick_row" => {
                if let Ok(idx) = text(payload, "value").parse::<usize>() {
                    if self.pick_rows.len() > 1 && idx < self.pick_rows.len() {
                        self.pick_rows.remove(idx);
                    }
                }
            }
            "save_pick" => {
                self.grants(db, scope).await?;
                if !self.can_pick {
                    self.flash.error(DENIED_PICK);
                } else if let Some(list) = self.list.clone() {
                    read_confirm_pick_form(payload, &mut self.pick_rows);
                    let input = confirm_pick_payload(
                        list.company_id,
                        list.id,
                        list.revision,
                        &self.pick_rows,
                    );
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "save_pick",
                        crate::agent::PICKING_CONFIRM,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => {
                            self.picking = false;
                            self.flash.success("Pick confirmed.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "open_pack" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(list) = &self.list {
                    self.packing = true;
                    self.pack_form.clear();
                    self.pack_rows = list
                        .allocations
                        .iter()
                        .filter(|a| a.unpacked_quantity() > Decimal::ZERO)
                        .map(|a| DraftPackRow {
                            package_type: "Carton".into(),
                            allocation_id: a.id.to_string(),
                            quantity: a.unpacked_quantity().to_string(),
                            weight_unit: "kg".into(),
                            dimension_unit: "cm".into(),
                            ..Default::default()
                        })
                        .collect();
                    if self.pack_rows.is_empty() {
                        self.pack_rows.push(DraftPackRow {
                            package_type: "Carton".into(),
                            ..Default::default()
                        });
                    }
                }
            }
            "close_pack" => self.packing = false,
            "pack_form" => read_pack_form(payload, &mut self.pack_form, &mut self.pack_rows),
            "add_pack_row" => {
                let first_alloc = self
                    .list
                    .as_ref()
                    .and_then(|l| {
                        l.allocations
                            .iter()
                            .find(|a| a.unpacked_quantity() > Decimal::ZERO)
                            .map(|a| a.id.to_string())
                    })
                    .unwrap_or_default();
                self.pack_rows.push(DraftPackRow {
                    package_type: "Carton".into(),
                    allocation_id: first_alloc,
                    weight_unit: "kg".into(),
                    dimension_unit: "cm".into(),
                    ..Default::default()
                });
            }
            "remove_pack_row" => {
                if let Ok(idx) = text(payload, "value").parse::<usize>() {
                    if self.pack_rows.len() > 1 && idx < self.pack_rows.len() {
                        self.pack_rows.remove(idx);
                    }
                }
            }
            "save_packing_list" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(list) = self.list.clone() {
                    read_pack_form(payload, &mut self.pack_form, &mut self.pack_rows);
                    let input = create_packing_payload(
                        list.company_id,
                        list.id,
                        &self.pack_form,
                        &self.pack_rows,
                    );
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "save_packing_list",
                        crate::agent::PACKING_CREATE,
                        input,
                    )
                    .await?
                    {
                        Ok(wrote) => {
                            let pkg_id = wrote.number("id")?;
                            self.packing = false;
                            self.redirect =
                                Some((packing_address(pkg_id), "Packing list created.".into()));
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "transition" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let Some(list) = &self.list {
                    let reason = text(payload, "reason").trim().to_owned();
                    if reason.is_empty() {
                        self.flash.error("Enter a cancellation reason.");
                    } else {
                        self.pending_cancel = Some((reason, list.revision));
                    }
                }
            }
            "confirm_cancel_picking" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.error(DENIED_MANAGE);
                } else if let (Some(list), Some((reason, rev))) =
                    (self.list.clone(), self.pending_cancel.take())
                {
                    let input = json!({
                        "company_id": list.company_id,
                        "id": list.id,
                        "expected_revision": rev,
                        "reason": reason,
                    });
                    match calls::submit(
                        db,
                        &self.core,
                        scope,
                        credential,
                        "confirm_cancel_picking",
                        crate::agent::PICKING_CANCEL,
                        input,
                    )
                    .await?
                    {
                        Ok(_) => self.flash.success("Picking list cancelled."),
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for PickingListPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.lines_grid.params(values)?;
                    self.allocs_grid.params(values)?;
                    self.packings_grid.params(values)?;
                    self.history_grid.params(values)?;
                }
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?;
                }
            }
            if let Some((to, message)) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(to),
                    flash: Some((StatusKind::Success, message)),
                    ..LiveBody::default()
                });
            }
            self.load(request.db, request.scope).await?;
            let html = self.render()?;
            let mut query = self.lines_grid.list.to_params();
            query.extend(self.allocs_grid.list.to_params());
            query.extend(self.packings_grid.list.to_params());
            query.extend(self.history_grid.list.to_params());
            Ok(LiveBody {
                html,
                query,
                rows: self.list.as_ref().map_or(0, |l| l.lines.len()),
                ..LiveBody::default()
            })
        })
    }
}
