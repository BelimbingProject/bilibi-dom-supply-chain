//! Company-scoped picker choices and hybrid `Combobox` / free-text helpers for
//! picking lists, pick confirmations, and packing lists.
//!
//! Reads optional Factory Inventory and Core Product catalogs through
//! `bilibi_agent_api::Registry` and falls back cleanly to Supply Chain's own
//! recorded company codes when unmounted or unauthorized.
use super::picking_catalog_reads::{
    read_core_products, read_factory_identities, read_factory_materials, read_factory_units,
    IdentityRow,
};
use super::{or_empty, render, Core};
use crate::display_names::LocationNames;
use crate::picking_records::quantity_unit;
use crate::{ConfirmedSalesOrder, PickingList, PickingListLine};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Choice, Combobox, Field, Html};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

const CUSTOM_CODE_PREFIX: &str = "__custom__:";

pub(super) fn decode_custom_code(raw: &str) -> String {
    raw.strip_prefix(CUSTOM_CODE_PREFIX)
        .unwrap_or(raw)
        .to_owned()
}

pub(super) struct CodeControlSpec<'a> {
    pub id: &'a str,
    pub form: &'a str,
    pub name: &'a str,
    pub label: &'a str,
    pub value: &'a str,
    pub placeholder: &'a str,
    pub hint: &'a str,
    pub required: bool,
    pub allow_custom: bool,
    pub case_insensitive: bool,
    pub custom_label: &'a str,
    pub wrapper_class: &'a str,
    pub autofocus: bool,
    pub debounce: Option<&'a str>,
    pub options: &'a [Choice],
    pub errors: &'a [String],
}

impl Default for CodeControlSpec<'_> {
    fn default() -> Self {
        Self {
            id: "",
            form: "",
            name: "",
            label: "",
            value: "",
            placeholder: "",
            hint: "",
            required: false,
            allow_custom: true,
            case_insensitive: false,
            custom_label: "Use code",
            wrapper_class: "",
            autofocus: false,
            debounce: None,
            options: &[],
            errors: &[],
        }
    }
}

pub(super) fn code_control(spec: CodeControlSpec<'_>) -> Result<Html> {
    if spec.options.is_empty() && spec.allow_custom {
        let mut field = Field::in_form(spec.form, spec.name)
            .id(spec.id)
            .label(spec.label)
            .value(spec.value)
            .placeholder(spec.placeholder)
            .hint(spec.hint);
        if !spec.wrapper_class.is_empty() {
            field = field.wrapper_class(spec.wrapper_class);
        }
        if spec.required {
            field = field.required();
        }
        if spec.autofocus {
            field.attrs.autofocus = true;
        }
        if let Some(ms) = spec.debounce {
            field = field.attr("data-debounce", ms);
        }
        if !spec.errors.is_empty() {
            field.errors = spec.errors.to_vec();
        }
        return render(&field);
    }

    let mut options = spec.options.to_vec();
    let trimmed = spec.value.trim();
    let current = if trimmed.is_empty() {
        String::new()
    } else if let Some(found) = options.iter().find(|opt| opt.value == trimmed).or_else(|| {
        spec.case_insensitive
            .then(|| {
                options
                    .iter()
                    .find(|opt| opt.value.eq_ignore_ascii_case(trimmed))
            })
            .flatten()
    }) {
        found.value.clone()
    } else {
        options.insert(0, Choice::new(trimmed, trimmed));
        trimmed.to_owned()
    };

    let mut combo = Combobox::new(spec.id, format!("{}[{}]", spec.form, spec.name))
        .label(spec.label)
        .value(current)
        .options(options)
        .placeholder(spec.placeholder)
        .hint(spec.hint);
    if !spec.wrapper_class.is_empty() {
        combo = combo.wrapper_class(spec.wrapper_class);
    }
    if !spec.errors.is_empty() {
        combo = combo.errors(spec.errors.to_vec());
    }
    if spec.required {
        combo.attrs.required = true;
    }
    if spec.autofocus {
        combo.attrs.autofocus = true;
    }
    if spec.allow_custom {
        combo = combo.create(CUSTOM_CODE_PREFIX, spec.custom_label);
    }
    render(&combo)
}

fn location_choice(code: &str, name: &str) -> Choice {
    let code = code.trim();
    let name = name.trim();
    if !name.is_empty() && !name.eq_ignore_ascii_case(code) {
        Choice::new(name, code).detail(code)
    } else {
        Choice::new(code, code)
    }
}

pub(super) async fn load_location_choices(
    core: &Core,
    db: &mut Db,
    scope: &Scope,
    company_id: i64,
) -> Result<Vec<Choice>> {
    let mut by_loc: BTreeMap<String, String> = BTreeMap::new();
    let factory_locations = core.resolve_locations(db, scope, &[company_id]).await;
    for (code, name) in factory_locations.for_company(company_id) {
        by_loc.insert(code, name);
    }
    for code in or_empty(
        core.warehouse
            .list_location_codes(db, scope, company_id)
            .await,
    )? {
        let normalized = code.trim().to_uppercase();
        if !normalized.is_empty() {
            by_loc.entry(normalized).or_default();
        }
    }
    Ok(by_loc
        .into_iter()
        .map(|(code, name)| location_choice(&code, &name))
        .collect())
}

#[derive(Clone, Debug, Default)]
pub(super) struct LocationChoiceCatalog {
    pub company_id: i64,
    pub locations: Vec<Choice>,
}

impl LocationChoiceCatalog {
    pub(super) async fn load(
        core: &Core,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Self> {
        Ok(Self {
            company_id,
            locations: load_location_choices(core, db, scope, company_id).await?,
        })
    }
}

fn item_choice(code: &str, name: &str) -> Choice {
    let code = code.trim();
    let name = name.trim();
    if !name.is_empty() && !name.eq_ignore_ascii_case(code) {
        Choice::new(format!("{code} — {name}"), code)
    } else {
        Choice::new(code, code)
    }
}

fn unit_choice(code: &str, name: &str) -> Choice {
    let code = code.trim();
    let name = name.trim();
    if !name.is_empty() && !name.eq_ignore_ascii_case(code) {
        Choice::new(name, code).detail(code)
    } else {
        Choice::new(code, code)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ItemChoiceInfo {
    pub code: String,
    pub name: String,
    pub unit: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PickingChoiceCatalog {
    pub company_id: i64,
    pub locations: Vec<Choice>,
    pub items: Vec<ItemChoiceInfo>,
    pub units: Vec<Choice>,
    pub bins: Vec<(String, String)>,
}

impl PickingChoiceCatalog {
    pub(super) async fn load(
        core: &Core,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Self> {
        let locations = load_location_choices(core, db, scope, company_id).await?;

        let (known_items, known_units, known_bins) = match core
            .warehouse
            .list_picking_line_options(db, scope, company_id)
            .await
        {
            Ok(v) => v,
            Err(Error::Forbidden | Error::NotFound) => (Vec::new(), Vec::new(), Vec::new()),
            Err(err) => return Err(err),
        };

        let mut item_map: BTreeMap<String, ItemChoiceInfo> = BTreeMap::new();
        let mut unit_map: BTreeMap<String, (String, String)> = BTreeMap::new();

        for (code, name) in read_factory_units(core, db, scope, company_id).await {
            unit_map
                .entry(code.to_lowercase())
                .or_insert_with(|| (code, name));
        }

        for mat in read_factory_materials(core, db, scope, company_id).await {
            let key = mat.code.to_uppercase();
            if !mat.unit.is_empty() {
                unit_map
                    .entry(mat.unit.to_lowercase())
                    .or_insert_with(|| (mat.unit.clone(), String::new()));
            }
            item_map.entry(key).or_insert(mat);
        }

        for prod in read_core_products(core, db, scope).await {
            let key = prod.code.to_uppercase();
            if !prod.unit.is_empty() {
                unit_map
                    .entry(prod.unit.to_lowercase())
                    .or_insert_with(|| (prod.unit.clone(), String::new()));
            }
            item_map
                .entry(key)
                .and_modify(|existing| {
                    if existing.name.is_empty() {
                        existing.name.clone_from(&prod.name);
                    }
                    if existing.unit.is_empty() {
                        existing.unit.clone_from(&prod.unit);
                    }
                })
                .or_insert(prod);
        }

        for ki in known_items {
            let key = ki.item_ref.trim().to_uppercase();
            if key.is_empty() {
                continue;
            }
            let desc = ki.description.unwrap_or_default().trim().to_owned();
            let unit = ki.unit.trim().to_owned();
            if !unit.is_empty() {
                unit_map
                    .entry(unit.to_lowercase())
                    .or_insert_with(|| (unit.clone(), String::new()));
            }
            item_map
                .entry(key)
                .and_modify(|existing| {
                    if existing.name.is_empty() && !desc.is_empty() {
                        existing.name.clone_from(&desc);
                    }
                    if existing.unit.is_empty() && !unit.is_empty() {
                        existing.unit.clone_from(&unit);
                    }
                })
                .or_insert(ItemChoiceInfo {
                    code: ki.item_ref.trim().to_owned(),
                    name: desc,
                    unit,
                });
        }

        for u in known_units {
            let trimmed = u.trim();
            if !trimmed.is_empty() {
                unit_map
                    .entry(trimmed.to_lowercase())
                    .or_insert_with(|| (trimmed.to_owned(), String::new()));
            }
        }

        let items = item_map.into_values().collect();
        let units = unit_map
            .into_values()
            .map(|(code, name)| unit_choice(&code, &name))
            .collect();
        let bins = known_bins
            .into_iter()
            .map(|b| (b.bin_code, b.warehouse_location_code))
            .collect();

        Ok(Self {
            company_id,
            locations,
            items,
            units,
            bins,
        })
    }

    pub(super) fn item_choices(&self, order: Option<&ConfirmedSalesOrder>) -> Vec<Choice> {
        if let Some(so) = order {
            let mut seen = BTreeSet::new();
            let mut choices = Vec::new();
            for line in &so.lines {
                if seen.insert(line.item_ref.trim().to_uppercase()) {
                    choices.push(item_choice(
                        &line.item_ref,
                        line.description.as_deref().unwrap_or(""),
                    ));
                }
            }
            return choices;
        }
        self.items
            .iter()
            .map(|i| item_choice(&i.code, &i.name))
            .collect()
    }

    pub(super) fn item_info(
        &self,
        code: &str,
        order: Option<&ConfirmedSalesOrder>,
    ) -> Option<ItemChoiceInfo> {
        let needle = code.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(so) = order {
            if let Some(line) = so
                .lines
                .iter()
                .find(|l| l.item_ref.trim().eq_ignore_ascii_case(needle))
            {
                return Some(ItemChoiceInfo {
                    code: line.item_ref.clone(),
                    name: line.description.clone().unwrap_or_default(),
                    unit: line.unit.clone(),
                });
            }
        }
        self.items
            .iter()
            .find(|i| i.code.eq_ignore_ascii_case(needle))
            .cloned()
    }

    pub(super) fn unit_choices(
        &self,
        order: Option<&ConfirmedSalesOrder>,
        item_ref: &str,
    ) -> Vec<Choice> {
        if let Some(so) = order {
            let needle = item_ref.trim();
            let mut matching: Vec<String> = so
                .lines
                .iter()
                .filter(|l| needle.is_empty() || l.item_ref.trim().eq_ignore_ascii_case(needle))
                .map(|l| l.unit.clone())
                .collect();
            if matching.is_empty() {
                matching = so.lines.iter().map(|l| l.unit.clone()).collect();
            }
            let mut seen = BTreeSet::new();
            return matching
                .into_iter()
                .filter(|u| seen.insert(u.to_lowercase()))
                .map(|u| Choice::new(&u, &u))
                .collect();
        }
        self.units.clone()
    }

    pub(super) fn bin_choices(&self, warehouse_location: &str) -> Vec<Choice> {
        let loc = warehouse_location.trim();
        let mut seen = BTreeSet::new();
        let mut prioritized = Vec::new();
        let mut others = Vec::new();
        for (bin, bin_loc) in &self.bins {
            if !loc.is_empty() && bin_loc.eq_ignore_ascii_case(loc) {
                if seen.insert(bin.to_uppercase()) {
                    prioritized.push(Choice::new(bin, bin));
                }
            } else {
                others.push(bin);
            }
        }
        for bin in others {
            if seen.insert(bin.to_uppercase()) {
                prioritized.push(Choice::new(bin, bin));
            }
        }
        prioritized
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LotChoiceCatalog {
    pub picking_list_id: i64,
    by_sku: HashMap<String, Vec<Choice>>,
}

impl LotChoiceCatalog {
    pub(super) async fn load(
        core: &Core,
        db: &mut Db,
        scope: &Scope,
        list: &PickingList,
        locations: &LocationNames,
    ) -> Result<Self> {
        let mut out = Self {
            picking_list_id: list.id,
            by_sku: HashMap::new(),
        };
        let wh_code = list.warehouse_location_code.trim();
        let wh_name = locations.display(list.company_id, wh_code);

        let mut identities = read_factory_identities(core, db, scope, list.company_id).await;
        identities.sort_by(|a, b| {
            let a_here = location_matches(&a.location, wh_code, wh_name);
            let b_here = location_matches(&b.location, wh_code, wh_name);
            b_here.cmp(&a_here).then_with(|| a.code.cmp(&b.code))
        });

        let mut seen_sku: HashMap<String, BTreeSet<String>> = HashMap::new();

        for ident in identities {
            let detail = format_identity_detail(&ident);
            let choice = if detail.is_empty() {
                Choice::new(&ident.code, &ident.code)
            } else {
                Choice::new(&ident.code, &ident.code).detail(detail)
            };
            let sku_key = ident.sku.trim().to_uppercase();
            if !sku_key.is_empty()
                && seen_sku
                    .entry(sku_key.clone())
                    .or_default()
                    .insert(ident.code.clone())
            {
                out.by_sku.entry(sku_key).or_default().push(choice);
            }
        }

        let item_refs: Vec<String> = list
            .lines
            .iter()
            .map(|l| l.item_ref.trim().to_uppercase())
            .filter(|s| !s.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let known_lots = match core
            .warehouse
            .list_lot_codes(db, scope, list.company_id, &item_refs)
            .await
        {
            Ok(v) => v,
            Err(Error::Forbidden | Error::NotFound) => Vec::new(),
            Err(err) => return Err(err),
        };
        for kl in known_lots {
            let sku_key = kl.item_ref.trim().to_uppercase();
            let lot_code = kl.lot_code.trim();
            if sku_key.is_empty() || lot_code.is_empty() {
                continue;
            }
            if seen_sku
                .entry(sku_key.clone())
                .or_default()
                .insert(lot_code.to_owned())
            {
                out.by_sku
                    .entry(sku_key)
                    .or_default()
                    .push(Choice::new(lot_code, lot_code));
            }
        }
        Ok(out)
    }

    pub(super) fn for_line(&self, line: &PickingListLine) -> Vec<Choice> {
        self.by_sku
            .get(&line.item_ref.trim().to_uppercase())
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct PackingChoiceCatalog {
    pub company_id: i64,
    pub package_types: Vec<Choice>,
    pub weight_units: Vec<Choice>,
    pub dimension_units: Vec<Choice>,
}

impl PackingChoiceCatalog {
    pub(super) async fn load(
        core: &Core,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Self> {
        let saved = match core
            .warehouse
            .list_packing_choice_options(db, scope, company_id)
            .await
        {
            Ok(v) => v,
            Err(Error::Forbidden | Error::NotFound) => Default::default(),
            Err(err) => return Err(err),
        };
        let factory_units = read_factory_units(core, db, scope, company_id).await;

        let mut pkg_map: BTreeMap<String, String> = BTreeMap::new();
        if !saved.package_types.is_empty() {
            pkg_map.insert("carton".to_owned(), "Carton".to_owned());
            for pt in saved.package_types {
                let trimmed = pt.trim();
                if !trimmed.is_empty() {
                    pkg_map
                        .entry(trimmed.to_lowercase())
                        .or_insert_with(|| trimmed.to_owned());
                }
            }
        }
        let package_types = pkg_map
            .into_values()
            .map(|pt| Choice::new(&pt, &pt))
            .collect();

        let build_unit_choices = |saved_units: Vec<String>| -> Vec<Choice> {
            let mut map: BTreeMap<String, (String, String)> = BTreeMap::new();
            for (code, name) in &factory_units {
                map.entry(code.to_lowercase())
                    .or_insert_with(|| (code.clone(), name.clone()));
            }
            for u in saved_units {
                let trimmed = u.trim();
                if !trimmed.is_empty() {
                    map.entry(trimmed.to_lowercase())
                        .or_insert_with(|| (trimmed.to_owned(), String::new()));
                }
            }
            map.into_values()
                .map(|(code, name)| unit_choice(&code, &name))
                .collect()
        };

        Ok(Self {
            company_id,
            package_types,
            weight_units: build_unit_choices(saved.weight_units),
            dimension_units: build_unit_choices(saved.dimension_units),
        })
    }
}

fn location_matches(locations_csv: &str, code: &str, name: &str) -> bool {
    if locations_csv.trim().is_empty() {
        return false;
    }
    locations_csv.split(',').map(str::trim).any(|part| {
        (!code.is_empty() && part.eq_ignore_ascii_case(code))
            || (!name.is_empty() && part.eq_ignore_ascii_case(name))
    })
}

fn format_identity_detail(ident: &IdentityRow) -> String {
    let qty_part = match Decimal::from_str(ident.on_hand.trim()) {
        Ok(qty) => quantity_unit(qty, &ident.unit_code),
        Err(_) => {
            let trimmed = ident.on_hand.trim();
            if trimmed.is_empty() {
                String::new()
            } else if ident.unit_code.trim().is_empty() {
                trimmed.to_owned()
            } else {
                format!("{trimmed} {}", ident.unit_code.trim())
            }
        }
    };
    let loc = ident.location.trim();
    match (qty_part.is_empty(), loc.is_empty()) {
        (false, false) => format!("{qty_part} · {loc}"),
        (false, true) => qty_part,
        (true, false) => loc.to_owned(),
        (true, true) => String::new(),
    }
}
