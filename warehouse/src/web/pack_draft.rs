//! Shared create and replace editor. Row keys survive moves and removals.
//! Package numbers are their displayed order, just as in packing_packages.
use super::pick_draft::{balance, quantity_error};
use super::picking_choices::{
    code_control, decode_custom_code, CodeControlSpec, PackingChoiceCatalog,
};
use super::picking_forms::build_packing_header_fields;
use super::{render, text};
use crate::delivery_drafts::DeliveryDraft;
use crate::picking_records::quantity_unit;
use crate::{validate::positive_quantity, PackingList, PickingAllocation, PickingList};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_ui::{params, Choice, Combobox, Field, FlashMap, Html};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

const FACTS: [(&str, &str); 9] = [
    ("package_type", "Package type"),
    ("gross_weight", "Gross weight"),
    ("net_weight", "Net weight"),
    ("weight_unit", "Weight unit"),
    ("length", "Length"),
    ("width", "Width"),
    ("height", "Height"),
    ("dimension_unit", "Dimension unit"),
    ("notes", "Package notes"),
];

struct Item {
    key: usize,
    allocation: i64,
    quantity: String,
}

struct Package {
    key: usize,
    facts: HashMap<String, String>,
    items: Vec<Item>,
    details: bool,
}

impl Package {
    fn new(key: usize) -> Self {
        Self {
            key,
            facts: HashMap::from([("package_type".into(), "Carton".into())]),
            items: Vec::new(),
            details: false,
        }
    }

    fn json(&self) -> Value {
        let mut package = json!(self.facts);
        package["lines"] = Value::Array(
            self.items
                .iter()
                .map(|item| {
                    json!({
                        "picking_allocation_id":item.allocation, "quantity":item.quantity,
                    })
                })
                .collect(),
        );
        package
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Picker {
    Move(usize),
    Add(usize),
}

pub(super) struct PackDraft {
    revision: Option<i32>,
    header: HashMap<String, String>,
    delivery_drafts: Vec<DeliveryDraft>,
    matched_delivery_id: Option<i64>,
    packages: Vec<Package>,
    allocations: BTreeMap<i64, PickingAllocation>,
    next_key: usize,
    picker: Option<Picker>,
}

pub(super) fn delivery_draft_choice_label(draft: &DeliveryDraft) -> String {
    let mut parts = vec![format!("Delivery {}", draft.display_number())];
    if let Some(reference) = draft
        .reference
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(reference.to_owned());
    }
    if !draft.lines.is_empty() {
        let lines = draft
            .lines
            .iter()
            .map(|l| {
                format!(
                    "L{} {}",
                    l.order_line_number,
                    bilibi_locale::quantity(l.quantity)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(lines);
    }
    if let Some(ship_to) = draft
        .ship_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let first_line = ship_to
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(ship_to);
        parts.push(first_line.chars().take(60).collect());
    }
    parts.join(" · ")
}

pub(super) fn build_delivery_match_combobox(
    id: &str,
    drafts: &[DeliveryDraft],
    selected: Option<i64>,
) -> Option<Combobox> {
    if drafts.is_empty() && selected.is_none() {
        return None;
    }
    let mut options = vec![Choice::new("No matched delivery draft", "")];
    for draft in drafts {
        options.push(Choice::new(
            delivery_draft_choice_label(draft),
            draft.id.to_string(),
        ));
    }
    if let Some(sel) = selected {
        if !drafts.iter().any(|d| d.id == sel) {
            options.push(Choice::new(format!("Delivery #{sel}"), sel.to_string()));
        }
    }
    let current = selected.map(|id| id.to_string()).unwrap_or_default();
    Some(
        Combobox::new(id, "matched_delivery_id")
            .label("Match delivery draft")
            .hint("Choose an open delivery draft to fill address and reference and avoid a duplicate delivery.")
            .value(current)
            .options(options),
    )
}

impl PackDraft {
    pub fn new(
        list: &PickingList,
        current: Option<&PackingList>,
        delivery_drafts: Vec<DeliveryDraft>,
    ) -> Self {
        let mut draft = Self {
            revision: current.map(|p| p.revision),
            header: HashMap::new(),
            delivery_drafts,
            matched_delivery_id: current.and_then(|p| p.matched_delivery_id),
            packages: Vec::new(),
            allocations: BTreeMap::new(),
            next_key: 0,
            picker: None,
        };
        draft.refresh(list, current);
        if let Some(packing) = current {
            let number =
                |v: Option<Decimal>| v.map(|n| n.normalize().to_string()).unwrap_or_default();
            for pkg in &packing.packages {
                let mut package = Package::new(draft.key());
                let values = [
                    pkg.package_type.clone(),
                    number(pkg.gross_weight),
                    number(pkg.net_weight),
                    pkg.weight_unit.clone().unwrap_or_default(),
                    number(pkg.length),
                    number(pkg.width),
                    number(pkg.height),
                    pkg.dimension_unit.clone().unwrap_or_default(),
                    pkg.notes.clone().unwrap_or_default(),
                ];
                package.details = values[1..].iter().any(|v| !v.is_empty());
                for ((name, _), value) in FACTS.iter().zip(values) {
                    package.facts.insert((*name).into(), value);
                }
                for line in &pkg.lines {
                    package.items.push(Item {
                        key: draft.key(),
                        allocation: line.picking_allocation_id,
                        quantity: line.quantity.normalize().to_string(),
                    });
                }
                draft.packages.push(package);
            }
        } else {
            for a in &list.allocations {
                if a.unpacked_quantity() > Decimal::ZERO {
                    let mut package = Package::new(draft.key());
                    package.items.push(Item {
                        key: draft.key(),
                        allocation: a.id,
                        quantity: a.unpacked_quantity().normalize().to_string(),
                    });
                    draft.packages.push(package);
                }
            }
        }
        draft
    }

    // Always start from the saved reservations. Adding the draft's own
    // quantities back to a previous balance would double them on retry.
    pub fn refresh(&mut self, list: &PickingList, current: Option<&PackingList>) {
        self.allocations = list.allocations.iter().map(|a| (a.id, a.clone())).collect();
        if let Some(pk) = current {
            for line in pk.packages.iter().flat_map(|p| &p.lines) {
                if let Some(a) = self.allocations.get_mut(&line.picking_allocation_id) {
                    a.packed_quantity -= line.quantity;
                }
            }
        }
    }

    pub fn set_delivery_drafts(&mut self, drafts: Vec<DeliveryDraft>) {
        self.delivery_drafts = drafts;
    }

    fn key(&mut self) -> usize {
        let key = self.next_key;
        self.next_key += 1;
        key
    }

    fn balances(&self) -> BTreeMap<i64, Decimal> {
        let mut left: BTreeMap<_, _> = self
            .allocations
            .values()
            .map(|a| (a.id, a.unpacked_quantity()))
            .collect();
        for item in self.packages.iter().flat_map(|p| &p.items) {
            *left.entry(item.allocation).or_default() -=
                positive_quantity("quantity", &item.quantity).unwrap_or_default();
        }
        left
    }

    fn read(&mut self, payload: &Value) -> Result<()> {
        let values = params::form_values_checked(payload, "pack", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        for name in ["ship_to", "reference", "notes"] {
            if let Some(value) = values.get(name) {
                self.header.insert(name.into(), value.clone());
            }
        }
        for package in &mut self.packages {
            for (name, _) in FACTS {
                if let Some(v) = values.get(&format!("{}_{name}", package.key)) {
                    let val = if matches!(name, "package_type" | "weight_unit" | "dimension_unit") {
                        decode_custom_code(v)
                    } else {
                        v.clone()
                    };
                    package.facts.insert(name.into(), val);
                }
            }
            for item in &mut package.items {
                if let Some(v) = values.get(&format!("qty_{}", item.key)) {
                    item.quantity.clone_from(v);
                }
            }
        }
        Ok(())
    }

    fn move_item(&mut self, key: usize, to: usize) -> bool {
        let Some(source) = self
            .packages
            .iter()
            .position(|p| p.items.iter().any(|i| i.key == key))
        else {
            return false;
        };
        let Some(dest) = self.packages.iter().position(|p| p.key == to) else {
            return false;
        };
        if source == dest {
            return false;
        }
        let package = &mut self.packages[source];
        let Some(index) = package.items.iter().position(|i| i.key == key) else {
            return false;
        };
        let item = package.items.remove(index);
        // Keep a customised empty package until explicitly removed.
        let discard = package.items.is_empty()
            && !package.details
            && package.facts["package_type"] == "Carton";
        self.packages[dest].items.push(item);
        if discard {
            self.packages.remove(source);
        }
        true
    }

    pub fn event(&mut self, payload: &Value) -> Result<()> {
        let event = text(payload, "type");
        if event == "pack_form" {
            return self.read(payload);
        }
        if event == "match_delivery" {
            let raw = text(payload, "matched_delivery_id").trim();
            if raw.is_empty() {
                self.matched_delivery_id = None;
            } else if let Ok(did) = raw.parse::<i64>() {
                if let Some(draft) = self.delivery_drafts.iter().find(|d| d.id == did) {
                    self.matched_delivery_id = Some(did);
                    if let Some(ship_to) = draft.ship_to.as_deref().map(str::trim) {
                        if !ship_to.is_empty() {
                            self.header.insert("ship_to".into(), ship_to.to_owned());
                        }
                    }
                    if let Some(reference) = draft.reference.as_deref().map(str::trim) {
                        if !reference.is_empty() {
                            self.header.insert("reference".into(), reference.to_owned());
                        }
                    }
                }
            }
            return Ok(());
        }
        if event == "choose_package" {
            if let (Some(Picker::Move(key)), Ok(to)) =
                (self.picker, text(payload, "destination").parse())
            {
                if self.move_item(key, to) {
                    self.picker = None;
                }
            }
        } else if event == "choose_lot" {
            if let (Some(Picker::Add(to)), Ok(id)) =
                (self.picker, text(payload, "allocation").parse::<i64>())
            {
                let left = self.balances().get(&id).copied().unwrap_or_default();
                if left > Decimal::ZERO {
                    if let Some(index) = self.packages.iter().position(|p| p.key == to) {
                        let key = self.key();
                        self.packages[index].items.push(Item {
                            key,
                            allocation: id,
                            quantity: left.normalize().to_string(),
                        });
                        self.picker = None;
                    }
                }
            }
        } else if event == "add_package" {
            let key = self.key();
            self.packages.push(Package::new(key));
            self.picker = None;
        } else if let Ok(key) = text(payload, "key").parse::<usize>() {
            match event {
                "move_item" => self.picker = Some(Picker::Move(key)),
                "add_lot" => self.picker = Some(Picker::Add(key)),
                "remove_package" => {
                    if self.packages.len() > 1 {
                        self.packages.retain(|p| p.key != key);
                    }
                    self.picker = None;
                }
                "remove_item" => {
                    for pkg in &mut self.packages {
                        pkg.items.retain(|i| i.key != key);
                    }
                    self.picker = None;
                }
                "package_details" => {
                    if let Some(p) = self.packages.iter_mut().find(|p| p.key == key) {
                        p.details = true;
                    }
                    self.picker = None;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn payload(&self, company: i64, id: i64) -> Value {
        let mut input = if let Some(revision) = self.revision {
            json!({"id":id,"expected_revision":revision})
        } else {
            let mut header = json!(self.header);
            header["picking_list_id"] = json!(id);
            if let Some(did) = self.matched_delivery_id {
                header["matched_delivery_id"] = json!(did);
            }
            header
        };
        input["company_id"] = json!(company);
        input["packages"] = Value::Array(self.packages.iter().map(Package::json).collect());
        input
    }
}

#[derive(Template)]
#[template(path = "pack_draft.html")]
struct Dialog<'a> {
    flash: FlashMap<'a>,
    editing: bool,
    heading: &'static str,
    delivery_match: Option<Combobox>,
    header: Vec<Field>,
    notes: Field,
    packages: Vec<PackageView>,
    available: bool,
}

struct PackageView {
    key: usize,
    subtotal: String,
    kind: Html,
    details: Vec<Html>,
    items: Vec<ItemView>,
    add: Option<Combobox>,
}

struct ItemView {
    key: usize,
    label: String,
    balance: String,
    quantity: Field,
    destination: Option<Combobox>,
}

fn label(a: &PickingAllocation) -> String {
    format!(
        "{} · {} · Pick {}.{}",
        a.item_ref,
        a.lot_code
            .as_ref()
            .map(|v| format!("Lot {v}"))
            .unwrap_or_else(|| "No lot code".into()),
        a.pick_number,
        a.line_number
    )
}

impl PackDraft {
    pub fn dialog(&self, flash: FlashMap<'_>, choices: &PackingChoiceCatalog) -> Result<Html> {
        let left = self.balances();
        let available = left.values().any(|v| *v > Decimal::ZERO);
        let mut packages = Vec::new();
        for pkg in &self.packages {
            let mut totals = BTreeMap::<&str, Decimal>::new();
            let mut items = Vec::new();
            for item in &pkg.items {
                let a = self
                    .allocations
                    .get(&item.allocation)
                    .ok_or(Error::Internal)?;
                let remaining = left[&a.id];
                let raw = &item.quantity;
                let mut quantity = Field::in_form("pack", &format!("qty_{}", item.key))
                    .id(format!("pack-qty-{}", item.key))
                    .label(format!("Quantity ({})", a.unit))
                    .value(raw)
                    .attr("inputmode", "decimal")
                    .attr("data-debounce", "180");
                if let Some(message) = quantity_error(raw) {
                    quantity.errors.push(message);
                } else if remaining < Decimal::ZERO {
                    quantity.errors.push(format!(
                        "Reduce the total by {}.",
                        quantity_unit(-remaining, &a.unit)
                    ));
                }
                *totals.entry(&a.unit).or_default() +=
                    positive_quantity("quantity", raw).unwrap_or_default();
                let destination = (self.picker == Some(Picker::Move(item.key))).then(|| {
                    Combobox::new("pack-destination", "destination")
                        .label("Move to package")
                        .options(
                            self.packages
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| p.key != pkg.key)
                                .map(|(i, p)| {
                                    Choice::new(
                                        format!("Package {} · {}", i + 1, p.facts["package_type"]),
                                        p.key.to_string(),
                                    )
                                })
                                .collect(),
                        )
                });
                items.push(ItemView {
                    key: item.key,
                    label: label(a),
                    quantity,
                    destination,
                    balance: format!(
                        "{} picked · {} assigned · {}",
                        quantity_unit(a.picked_quantity, &a.unit),
                        bilibi_locale::quantity(a.picked_quantity - remaining),
                        balance(remaining)
                    ),
                });
            }
            let subtotal = totals
                .iter()
                .map(|(unit, n)| quantity_unit(*n, unit))
                .collect::<Vec<_>>()
                .join(" · ");
            let field = |(name, title): (&str, &str)| -> Result<Html> {
                let id = format!("pkg-{}-{name}", pkg.key);
                let field_name = format!("{}_{name}", pkg.key);
                let value = pkg.facts.get(name).map_or("", String::as_str);
                match name {
                    "package_type" => code_control(CodeControlSpec {
                        id: &id,
                        form: "pack",
                        name: &field_name,
                        label: title,
                        value,
                        required: true,
                        allow_custom: true,
                        custom_label: "Use package type",
                        options: &choices.package_types,
                        ..Default::default()
                    }),
                    "weight_unit" => code_control(CodeControlSpec {
                        id: &id,
                        form: "pack",
                        name: &field_name,
                        label: title,
                        value,
                        allow_custom: true,
                        custom_label: "Use unit",
                        options: &choices.weight_units,
                        ..Default::default()
                    }),
                    "dimension_unit" => code_control(CodeControlSpec {
                        id: &id,
                        form: "pack",
                        name: &field_name,
                        label: title,
                        value,
                        allow_custom: true,
                        custom_label: "Use unit",
                        options: &choices.dimension_units,
                        ..Default::default()
                    }),
                    _ => {
                        let mut f = Field::in_form("pack", &field_name)
                            .id(id)
                            .label(title)
                            .value(value);
                        if matches!(
                            name,
                            "gross_weight" | "net_weight" | "length" | "width" | "height"
                        ) {
                            f = f.attr("inputmode", "decimal");
                        } else if name == "notes" {
                            f = f.wrapper_class("sm:col-span-2");
                        }
                        render(&f)
                    }
                }
            };
            let add = (self.picker == Some(Picker::Add(pkg.key)) && available).then(|| {
                Combobox::new("pack-allocation", "allocation")
                    .label("Picked lot")
                    .options(
                        self.allocations
                            .values()
                            .filter(|a| left[&a.id] > Decimal::ZERO)
                            .map(|a| {
                                Choice::new(
                                    format!(
                                        "{} · {} left",
                                        label(a),
                                        quantity_unit(left[&a.id], &a.unit)
                                    ),
                                    a.id.to_string(),
                                )
                            })
                            .collect(),
                    )
            });
            packages.push(PackageView {
                key: pkg.key,
                subtotal,
                kind: field(FACTS[0])?,
                items,
                add,
                details: if pkg.details {
                    FACTS[1..]
                        .iter()
                        .copied()
                        .map(field)
                        .collect::<Result<Vec<_>>>()?
                } else {
                    Vec::new()
                },
            });
        }
        let (header, notes) = build_packing_header_fields("pack", "pack", &self.header);
        let delivery_match = if self.revision.is_none() {
            build_delivery_match_combobox(
                "pack-matched-delivery",
                &self.delivery_drafts,
                self.matched_delivery_id,
            )
        } else {
            None
        };
        render(&Dialog {
            flash,
            editing: self.revision.is_some(),
            heading: if self.revision.is_some() {
                "Edit packages"
            } else {
                "Create packing list"
            },
            delivery_match,
            header,
            notes,
            packages,
            available,
        })
    }
}
