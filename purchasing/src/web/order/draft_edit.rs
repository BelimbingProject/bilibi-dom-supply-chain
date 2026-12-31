//! Edit a draft purchase order on its record page using the shared line editor
//! and the `supply_chain.purchasing.order.update` contract.
use super::super::item_fill::{FillTarget, ItemFills};
use super::super::line_editor::{refusal_text, LineEditor, LineKind};
use super::super::orders::{
    draft_order_lines, paste_order_lines, take_order_lines, LineGuide, ORDER_LINE_FIELDS,
};
use super::super::{or_empty, render, text, Core, Flash};
use super::OrderPage;
use crate::{Order, OrderChanges, OrderStatus, PriceAgreement, Supplier, TaxCode};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Button, ButtonVariant, Choice, Combobox, Field, FlashMap, Html, InputKind};
use serde_json::Value;
use std::collections::HashMap;

static EDIT_LINES: LineKind = LineKind {
    form: "order",
    noun: "purchase order",
    fields: ORDER_LINE_FIELDS,
    add_event: "edit_add_line",
    remove_event: "edit_remove_line",
    paste_event: "edit_paste_lines",
};

#[derive(Template)]
#[template(path = "order_edit.html")]
struct EditModal<'a> {
    title: String,
    flash: FlashMap<'a>,
    header_fields: Vec<Html>,
    notes: Field,
    custom: Vec<Html>,
    item_ref_suggestions: Vec<String>,
    lines: Html,
    actions: Html,
}

pub(super) struct DraftEditor {
    company_id: i64,
    order_id: i64,
    order_number: i64,
    expected_revision: String,
    form: HashMap<String, String>,
    lines: LineEditor,
    suppliers: Vec<Supplier>,
    taxes: Vec<TaxCode>,
    agreements: Vec<PriceAgreement>,
    currency_combo: Combobox,
    definitions: Vec<bilibi_custom_fields::Definition>,
    custom_controls: Vec<Html>,
    item_fills: ItemFills,
    flash: Flash,
}

impl DraftEditor {
    pub(super) async fn open(db: &Db, core: &Core, scope: &Scope, order: &Order) -> Result<Self> {
        let mut form = HashMap::from([
            ("order[supplier_id]".into(), order.supplier_id.to_string()),
            ("order[currency_code]".into(), order.currency_code.clone()),
            (
                "order[reference]".into(),
                order.reference.clone().unwrap_or_default(),
            ),
            (
                "order[expected_on]".into(),
                order.expected_on.clone().unwrap_or_default(),
            ),
            (
                "order[deliver_to]".into(),
                order.deliver_to.clone().unwrap_or_default(),
            ),
            (
                "order[notes]".into(),
                order.notes.clone().unwrap_or_default(),
            ),
        ]);
        let mut lines = LineEditor::new(&EDIT_LINES);
        lines.load(&mut form, order.lines.len(), |index, put| {
            let line = &order.lines[index];
            let mut price = line.unit_price.normalize();
            // money-rounding: display padding to currency minor_units; scale never shrinks so unit-price precision is preserved.
            price.rescale(price.scale().max(order.minor_units));
            put("description", line.description.clone());
            put(
                "external_item_ref",
                line.external_item_ref.clone().unwrap_or_default(),
            );
            put("quantity", line.quantity.normalize().to_string());
            put("unit", line.unit.clone());
            put("unit_price", price.to_string());
            put(
                "tax_code_id",
                line.tax_code_id
                    .map(|id| id.to_string())
                    .unwrap_or_default(),
            );
            put(
                "requested_on",
                line.requested_on.clone().unwrap_or_default(),
            );
            put(
                "confirmed_on",
                line.confirmed_on.clone().unwrap_or_default(),
            );
        });
        let definitions = crate::custom::definitions(db, scope, crate::custom::ORDER).await?;
        crate::custom::fill_form(&order.custom_fields, "order", &definitions, &mut form);
        let currency_combo = crate::request_approval::currencies()?
            .combobox(
                &**db.get().await?,
                scope,
                "order-edit-currency",
                "order[currency_code]",
                "Currency",
            )
            .await?;
        let mut editor = Self {
            company_id: order.company_id,
            order_id: order.id,
            order_number: order.order_number,
            expected_revision: crate::agent_operations::orders::revision(order),
            form,
            lines,
            suppliers: Vec::new(),
            taxes: Vec::new(),
            agreements: Vec::new(),
            currency_combo,
            definitions,
            custom_controls: Vec::new(),
            item_fills: ItemFills::default(),
            flash: Flash::default(),
        };
        editor.item_fills.keep_saved(
            &editor.lines,
            &editor.form,
            order.company_id,
            order.supplier_id,
        );
        editor.refresh(db, core, scope).await?;
        Ok(editor)
    }

    pub(super) async fn refresh(&mut self, db: &Db, core: &Core, scope: &Scope) -> Result<()> {
        let p = &core.purchasing;
        self.suppliers = or_empty(p.list_suppliers(db, scope, self.company_id, true).await)?;
        self.taxes = or_empty(p.list_tax_codes(db, scope, self.company_id, true).await)?;
        let supplier_id = self.selected_supplier();
        self.agreements = match supplier_id {
            Some(supplier) => or_empty(
                p.list_price_agreements(
                    db,
                    scope,
                    self.company_id,
                    Some(supplier),
                    crate::MAX_LIMIT,
                )
                .await,
            )?
            .into_iter()
            .filter(|agreement| agreement.active)
            .collect(),
            None => Vec::new(),
        };
        self.custom_controls =
            crate::custom::controls(db, scope, "order", &self.form, &self.definitions).await?;
        let company =
            bilibi_party_ids::OrganisationId::new(self.company_id).map_err(|_| Error::Invalid)?;
        let today =
            bilibi_datetime::company_today(&**db.get().await?, scope, Some(company)).await?;
        let supplier_id = self.selected_supplier().unwrap_or(0);
        let suggestion = super::super::order_currency::suggest(
            db,
            scope,
            &self.suppliers,
            self.company_id,
            self.selected_supplier(),
        )
        .await?;
        self.item_fills
            .prepare(
                db,
                scope,
                FillTarget {
                    company_id: self.company_id,
                    supplier_id,
                },
                &self.lines,
                &self.form,
                "order[currency_code]",
            )
            .await?;
        self.item_fills.apply(
            &mut self.form,
            &self.lines,
            "order[currency_code]",
            &suggestion.suggested,
            &today.to_string(),
            &self.agreements,
        );
        Ok(())
    }

    pub(super) fn clear_flash(&mut self, payload: &Value) {
        self.flash.clear(payload.get("key").and_then(Value::as_str));
    }

    fn selected_supplier(&self) -> Option<i64> {
        self.form
            .get("order[supplier_id]")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0 && self.suppliers.iter().any(|s| s.id == *id))
    }

    fn capture(&mut self, payload: &Value) {
        self.form = crate::custom::capture_form(payload, "order[");
        self.lines.keep_known(&mut self.form);
    }

    async fn handle(
        &mut self,
        db: &mut Db,
        core: &Core,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        match text(payload, "type") {
            "edit_form" => {
                self.capture(payload);
            }
            "edit_add_line" => {
                if let Err(sentence) = self.lines.add() {
                    self.flash.error(sentence);
                }
            }
            "edit_remove_line" => {
                if let Ok(row) = text(payload, "line").parse::<u32>() {
                    self.lines.remove(&mut self.form, row);
                }
            }
            "edit_paste_lines" => {
                match paste_order_lines(&mut self.lines, &mut self.form, &self.taxes) {
                    Ok(()) => self.flash = Flash::default(),
                    Err(sentence) => self.flash.error(sentence),
                }
            }
            "edit_save" => {
                self.capture(payload);
                let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
                let lines = take_order_lines(&mut self.lines, &self.form);
                let changes = OrderChanges {
                    supplier_id: super::super::id(payload, "order[supplier_id]").or_else(|| {
                        self.form
                            .get("order[supplier_id]")
                            .and_then(|raw| bilibi_ui::params::positive_id(Some(raw)))
                    }),
                    currency_code: Some(value("order[currency_code]")),
                    reference: Some(value("order[reference]")),
                    notes: Some(value("order[notes]")),
                    deliver_to: Some(value("order[deliver_to]")),
                    expected_on: Some(value("order[expected_on]")),
                    lines: Some(lines),
                    charges: None,
                    custom_fields: crate::custom::patch(&self.form, "order", &self.definitions),
                };
                match super::super::calls::submit_fields(
                    db,
                    core,
                    scope,
                    credential,
                    "edit_save",
                    crate::agent_operations::orders::UPDATE,
                    super::super::calls::order_update(
                        self.company_id,
                        self.order_id,
                        &self.expected_revision,
                        &changes,
                    ),
                )
                .await?
                {
                    Ok(_) => return Ok(true),
                    Err(fields) => self.flash.error(refusal_text(&fields)),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }

    pub(super) fn render(&self, today: jiff::civil::Date) -> Result<Html> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let field = |name: &str, title: &str| {
            Field::in_form("order", name)
                .label(title)
                .value(value(&format!("order[{name}]")))
        };
        let supplier_value = value("order[supplier_id]");
        let mut supplier_combo = Combobox::new("order-edit-supplier", "order[supplier_id]")
            .label("Supplier")
            .value(&supplier_value)
            .options(
                self.suppliers
                    .iter()
                    .map(|s| Choice::new(&s.name, s.id.to_string()).detail(&s.code))
                    .collect(),
            );
        supplier_combo.attrs.required = true;
        if self.suppliers.is_empty() {
            supplier_combo = supplier_combo.hint("Add an active supplier in Suppliers.");
        }
        let currency = value("order[currency_code]");
        let mut currency_combo = self.currency_combo.clone().value(&currency);
        currency_combo.attrs.required = true;
        let header_fields = vec![
            render(&supplier_combo)?,
            render(&currency_combo)?,
            render(&field("reference", "Supplier reference"))?,
            render(&field("deliver_to", "Deliver to").attr("maxlength", "500"))?,
            render(&field("expected_on", "Expected delivery").kind(InputKind::Date))?,
        ];
        let today = today.to_string();
        let item_ref_suggestions = self.item_fills.suggestions(&self.agreements, &today);
        let lines = draft_order_lines(
            &self.lines,
            &self.form,
            &self.taxes,
            &self.agreements,
            LineGuide {
                item_ref_suggestions: &item_ref_suggestions,
                currency: &currency,
                today: &today,
                has_supplier: self.selected_supplier().is_some(),
            },
        )?;
        let mut actions = render(&Button {
            id: "save-order-edit",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text("Save draft"),
            ..Button::default()
        })?;
        actions.push(&render(&Button {
            id: "cancel-order-edit",
            button_type: "button",
            event: "edit_close",
            body: Html::text("Cancel"),
            ..Button::default()
        })?);
        render(&EditModal {
            title: format!("Edit purchase order #{}", self.order_number),
            flash: self.flash.map(),
            header_fields,
            notes: field("notes", "Notes").kind(InputKind::Textarea),
            custom: self.custom_controls.clone(),
            item_ref_suggestions,
            lines,
            actions,
        })
    }
}

impl OrderPage {
    pub(super) async fn edit_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        self.grant(db, scope).await?;
        if !self.can_manage {
            self.draft_edit = None;
            self.flash.forbidden("change purchase orders");
            return Ok(false);
        }
        match text(payload, "type") {
            "edit_close" => {
                self.draft_edit = None;
                Ok(false)
            }
            "edit_open" => {
                self.pending = None;
                self.amendment = None;
                if let Some(o) = self
                    .order
                    .as_ref()
                    .filter(|o| !o.opening && o.status == OrderStatus::Draft)
                    .cloned()
                {
                    self.draft_edit = Some(DraftEditor::open(db, &self.core, scope, &o).await?);
                }
                Ok(false)
            }
            _ => {
                let saved = if let Some(editor) = &mut self.draft_edit {
                    editor
                        .handle(db, &self.core, scope, credential, payload)
                        .await?
                } else {
                    false
                };
                if saved {
                    self.draft_edit = None;
                    self.flash.success("Draft purchase order saved.");
                    Ok(true)
                } else {
                    if let Some(editor) = &mut self.draft_edit {
                        editor.refresh(db, &self.core, scope).await?;
                    }
                    Ok(false)
                }
            }
        }
    }
}
