//! Picking list detail page (`/supply-chain/picking-lists/{id}`): facts,
//! sequenced pick lines, confirm pick modal (with lot allocations & short pick),
//! create packing list modal, draft editor and cancel confirmation dialog.
use super::calls;
use super::lists::Grid;
use super::pack_draft::PackDraft;
use super::pick_draft::PickDraft;
use super::picking_forms::{
    build_pick_line_rows, build_picking_header_fields, draft_edit_lines, picking_lines_json,
    read_picking_draft_form, DraftPickLine, DraftPickLineRow,
};
use super::picking_view::{render_detail_tables, render_picking_facts};
use super::record_actions::{
    render_cancel_dialog, render_record_actions, CancelDialogSpec, CancelDraft,
};
use super::short_pick_view::{render_short_pick_summary, short_summary_badge};
use super::{capabilities, or_none, packing_address, picking_badge, render, text, Core, Flash};
use crate::display_names::{CustomerNames, LocationNames};
use crate::picking_contributions::PICKING_LISTS_PATH;
use crate::{ConfirmedSalesOrder, PackingList, PickingList, PickingStatus, PICK, PICKING_MANAGE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BackLink, Button, ButtonVariant, Cluster, EmptyState, Field, FlashMap, Html,
    StatusKind,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

#[derive(Template)]
#[template(path = "picking_list.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    list: Option<&'a PickingList>,
    status_line: Html,
    short_summary: Html,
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
    pick_dialog: Html,
    pack_dialog: Html,
    dialog: Html,
    missing: Html,
}

pub(super) struct PickingListPage {
    core: Arc<Core>,
    id: i64,
    list: Option<PickingList>,
    order: Option<ConfirmedSalesOrder>,
    packings: Vec<PackingList>,
    users: HashMap<i64, String>,
    customers: CustomerNames,
    locations: LocationNames,
    can_manage: bool,
    can_pick: bool,
    can_view_sales: bool,
    display: DisplayContext,
    lines_grid: Grid,
    allocs_grid: Grid,
    packings_grid: Grid,
    history_grid: Grid,
    editing: bool,
    edit_form: HashMap<String, String>,
    edit_lines: Vec<DraftPickLine>,
    picking: Option<PickDraft>,
    packing: Option<PackDraft>,
    pending_cancel: Option<CancelDraft>,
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
            order: None,
            packings: Vec::new(),
            users: HashMap::new(),
            customers: CustomerNames::default(),
            locations: LocationNames::default(),
            can_manage: false,
            can_pick: false,
            can_view_sales: false,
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
                &[
                    ("when", "When"),
                    ("move", "Status"),
                    ("reason", "Note"),
                    ("by", "By"),
                ],
                &[],
                query,
            )?,
            editing: false,
            edit_form: HashMap::new(),
            edit_lines: Vec::new(),
            picking: None,
            packing: None,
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
        self.can_view_sales = caps.contains("commerce.sales.view");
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
            let close_picking = match &mut self.picking {
                None => None,
                Some(_) if !self.can_pick => Some(None),
                Some(_) if !list.status.can_pick() => {
                    Some(Some("This picking list can no longer be picked."))
                }
                Some(draft) => (!draft.refresh(list))
                    .then_some(Some("This picking list changed. Open Confirm pick again.")),
            };
            if let Some(err) = close_picking {
                self.picking = None;
                match err {
                    Some(msg) => self.flash.error(msg),
                    None => self.flash.forbidden("confirm picks"),
                }
            }
            let cid = list.company_id;
            if !list.status.can_pack() || !self.can_manage {
                self.packing = None;
            } else if let Some(draft) = &mut self.packing {
                draft.refresh(list, None);
                if let Some(so_id) = list.sales_order_id {
                    let drafts = self
                        .core
                        .warehouse
                        .delivery_drafts_available(db, scope, cid, so_id, None)
                        .await?;
                    draft.set_delivery_drafts(drafts);
                }
            }
            if !self.can_manage || list.status != PickingStatus::Draft {
                self.editing = false;
            }
            if !self.can_manage || !list.status.can_cancel() {
                self.pending_cancel = None;
            }
            self.order = if let Some(so_id) = list
                .sales_order_id
                .filter(|_| list.lines.iter().any(|l| l.short_quantity > Decimal::ZERO))
            {
                or_none(
                    self.core
                        .warehouse
                        .get_confirmed_sales_order(db, scope, cid, so_id)
                        .await,
                )?
            } else {
                None
            };
            let user_ids: Vec<i64> = list
                .events
                .iter()
                .flat_map(|e| [Some(e.actor_user_id), e.actor_impersonator_id])
                .flatten()
                .collect();
            self.users = self.core.resolve_users(db, scope, user_ids).await?;
            let c_ref = [(
                list.customer_kind.as_deref(),
                list.customer_id,
                list.customer_code.as_deref(),
            )];
            self.customers = self.core.resolve_customers(db, scope, &c_ref).await?;
            self.locations = self.core.resolve_locations(db, scope, &[cid]).await;
            self.packings = self
                .core
                .warehouse
                .packing_lists_for_picking(db, scope, cid, list.id)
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
            self.order = None;
            self.packings.clear();
            self.users.clear();
            self.customers = CustomerNames::default();
            self.locations = LocationNames::default();
            self.editing = false;
            self.picking = None;
            self.packing = None;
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
                short_summary: Html::EMPTY,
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
                pick_dialog: Html::EMPTY,
                pack_dialog: Html::EMPTY,
                dialog: Html::EMPTY,
                missing,
            }
            .render()
            .map_err(|_| Error::Internal);
        };

        let mut status_parts = vec![picking_badge(list.status)?];
        if let Some(short_badge) = short_summary_badge(list)? {
            status_parts.push(short_badge);
        }
        let status_line = render(&Cluster {
            parts: status_parts,
        })?;
        let short_summary = render_short_pick_summary(list, self.order.as_ref(), &self.users)?;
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
        let facts = render_picking_facts(list, &self.locations, &self.customers)?;

        let mut buttons = Vec::new();
        if self.can_manage && list.status == PickingStatus::Draft {
            buttons.push(render(&Button {
                id: "edit-picking-list",
                button_type: "button",
                event: "open_edit",
                body: Html::text("Edit draft"),
                ..Button::default()
            })?);
        }
        let has_outstanding = list.lines.iter().any(|l| l.outstanding() > Decimal::ZERO);
        if self.can_pick && list.status.can_pick() && has_outstanding {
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
                variant: if has_outstanding {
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
            buttons.push(render(&Button {
                id: "cancel-picking-btn",
                button_type: "button",
                variant: ButtonVariant::Danger,
                event: "open_cancel",
                body: Html::text("Cancel picking list"),
                ..Button::default()
            })?);
        }
        let actions = render_record_actions(
            buttons,
            list.status.is_terminal(),
            list.status.as_str(),
            "picking list",
            "change picking lists",
        )?;

        let grids = [
            &self.lines_grid,
            &self.allocs_grid,
            &self.packings_grid,
            &self.history_grid,
        ];
        let (lines_table, allocations_table, packings_table, history_table) =
            render_detail_tables(&self.display, list, &self.packings, &self.users, grids)?;

        let (edit_fields, edit_notes) =
            build_picking_header_fields("edit", "pick-edit", &self.edit_form, false);
        let dialog = if let Some(draft) = &self.pending_cancel {
            let consequence = format!(
                "Picking list PKL-{} will be cancelled.",
                list.picking_number
            );
            render_cancel_dialog(
                CancelDialogSpec {
                    id: "cancel-picking-dialog",
                    form_id: "picking-cancel-form",
                    reason_id: "picking-cancel-reason",
                    consequence: &consequence,
                    detail: "The number and history stay, and the list can no longer be picked. This cannot be undone.",
                    confirm: "Cancel picking list",
                    working: "Cancelling…",
                    confirm_event: "confirm_cancel_picking",
                    cancel_event: "dismiss",
                },
                draft,
                self.flash.map(),
            )?
        } else {
            Html::EMPTY
        };

        View {
            flash: self.flash.map(),
            list: Some(list),
            status_line,
            short_summary,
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
            pick_dialog: self
                .picking
                .as_ref()
                .map(|draft| draft.dialog(self.flash.map(), &self.display, self.can_view_sales))
                .transpose()?
                .unwrap_or(Html::EMPTY),
            pack_dialog: self
                .packing
                .as_ref()
                .map(|draft| draft.dialog(self.flash.map()))
                .transpose()?
                .unwrap_or(Html::EMPTY),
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
            "clear-flash" => {
                self.flash.clear(payload.get("key").and_then(Value::as_str));
            }
            "dismiss" => {
                self.pending_cancel = None;
                self.flash = Flash::default();
            }
            "open_edit" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel picking lists");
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
                    self.edit_lines = draft_edit_lines(list);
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
                )?;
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
                    self.flash.forbidden("edit or cancel picking lists");
                } else if let Some(list) = self.list.clone() {
                    read_picking_draft_form(
                        payload,
                        "edit",
                        &mut self.edit_form,
                        &mut self.edit_lines,
                        None,
                    )?;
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
                    self.flash.forbidden("confirm picks");
                } else if let Some(list) = &self.list {
                    if list.status.can_pick()
                        && list.lines.iter().any(|l| l.outstanding() > Decimal::ZERO)
                    {
                        self.flash = Flash::default();
                        self.picking = Some(PickDraft::new(list));
                    }
                }
            }
            "close_pick" => self.picking = None,
            "pick_form" | "next_pick_field" | "add_pick_row" | "remove_pick_row" => {
                if let Some(draft) = &mut self.picking {
                    draft.event(payload)?;
                }
            }
            "reset_stale_pick" => {
                if let (Some(draft), Ok(line_id)) =
                    (&mut self.picking, text(payload, "key").parse::<i64>())
                {
                    if draft.reset_stale(line_id).is_some() {
                        self.flash = Flash::default();
                    }
                }
            }
            "dismiss_pick_notice" => {
                if let Some(draft) = &mut self.picking {
                    draft.dismiss_notice();
                }
            }
            "save_pick" => {
                self.grants(db, scope).await?;
                if !self.can_pick {
                    self.flash.forbidden("confirm picks");
                } else if let (Some(list), Some(draft)) = (&self.list, &mut self.picking) {
                    draft.event(payload)?;
                    let input = draft.payload(list);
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
                            self.picking = None;
                            self.flash.success("Pick confirmed.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "open_pack" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel picking lists");
                } else if let Some(list) = &self.list {
                    if list.status.can_pack() {
                        let drafts = if let Some(so_id) = list.sales_order_id {
                            self.core
                                .warehouse
                                .delivery_drafts_available(db, scope, list.company_id, so_id, None)
                                .await?
                        } else {
                            Vec::new()
                        };
                        self.flash = Flash::default();
                        self.packing = Some(PackDraft::new(list, None, drafts));
                    }
                }
            }
            "close_pack" => self.packing = None,
            "save_packing_list" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel picking lists");
                } else if let (Some(list), Some(draft)) = (&self.list, &self.packing) {
                    let input = draft.payload(list.company_id, list.id);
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
                            self.packing = None;
                            self.redirect =
                                Some((packing_address(pkg_id), "Packing list created.".into()));
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            "open_cancel" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel picking lists");
                } else if let Some(list) = &self.list {
                    if list.status.can_cancel() {
                        self.flash = Flash::default();
                        self.pending_cancel = Some(CancelDraft::new(list.revision));
                    }
                }
            }
            "confirm_cancel_picking" => {
                self.grants(db, scope).await?;
                if !self.can_manage {
                    self.flash.forbidden("edit or cancel picking lists");
                } else if let (Some(list), Some(draft)) =
                    (self.list.clone(), self.pending_cancel.as_mut())
                {
                    let submitted = text(payload, "reason");
                    let Some(reason) = draft.validate(submitted) else {
                        return Ok(());
                    };
                    let input = json!({
                        "company_id": list.company_id,
                        "id": list.id,
                        "expected_revision": draft.revision,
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
                        Ok(_) => {
                            self.pending_cancel = None;
                            self.flash.success("Picking list cancelled.");
                        }
                        Err(msg) => self.flash.error(msg),
                    }
                }
            }
            _ => {
                if let Some(draft) = &mut self.packing {
                    draft.event(payload)?;
                }
            }
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for PickingListPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let Some(draft) = &mut self.picking {
                draft.clear_focus();
            }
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
