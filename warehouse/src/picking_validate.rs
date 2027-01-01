//! Validation rules for picking lists, pick confirmations (reusing shared lot
//! allocation validation from `validate.rs`), and packing list packages.
use crate::picking_types::{
    ConfirmPickInput, ConfirmedSalesOrder, NewPackingPackage, NewPickingListLine,
    PickingAllocation, PickingList, PickingListLine,
};
use crate::validate::{
    location_code, positive_quantity, text, validate_lot_allocations, Checks, LotAllocationInput,
    LotAllocationTarget, ValidLotAllocation,
};
use crate::{FieldError, Refusal};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};

pub(crate) struct ValidPickingLine {
    pub line_number: i32,
    pub source_order_line_number: Option<i32>,
    pub product_id: Option<i64>,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub bin_code: Option<String>,
    pub pick_sequence: i32,
    pub requested_quantity: Decimal,
}

pub(crate) fn picking_lines(
    inputs: &[NewPickingListLine],
) -> std::result::Result<Vec<ValidPickingLine>, Refusal> {
    if inputs.is_empty() {
        return Err(Refusal::NoLines);
    }
    let mut checks = Checks::default();
    let mut raw_valid = Vec::with_capacity(inputs.len());
    for (idx, input) in inputs.iter().enumerate() {
        let line_no = idx + 1;
        let item_ref = checks
            .line(line_no, text("item_ref", &input.item_ref, 100, true))
            .unwrap_or_default();
        let description = checks.line(line_no, text("description", &input.description, 500, false));
        let unit = checks
            .line(line_no, text("unit", &input.unit, 32, true))
            .unwrap_or_default();
        let bin_code = checks.line(line_no, location_code("bin_code", &input.bin_code, false));
        if let Some(seq) = input.pick_sequence {
            if seq < 1 {
                checks.line::<()>(
                    line_no,
                    Err(FieldError::new("pick_sequence", "must be at least 1")),
                );
            }
        }
        if let Some(sol) = input.source_order_line_number {
            if sol < 1 {
                checks.line::<()>(
                    line_no,
                    Err(FieldError::new(
                        "source_order_line_number",
                        "must be at least 1",
                    )),
                );
            }
        }
        let requested_quantity = checks.line(
            line_no,
            positive_quantity("requested_quantity", &input.requested_quantity),
        );
        raw_valid.push((
            i32::try_from(line_no).unwrap_or(i32::MAX),
            input.source_order_line_number,
            input.product_id.filter(|id| *id > 0),
            item_ref,
            description,
            unit,
            bin_code,
            input.pick_sequence,
            requested_quantity,
        ));
    }
    checks.finish()?;

    // Compute default pick_sequence ordered by bin_code (NULLS LAST), then line_number
    // for any line that did not specify an explicit pick_sequence.
    let mut order_indices: Vec<usize> = (0..raw_valid.len()).collect();
    order_indices.sort_by(|&a, &b| {
        let bin_a = raw_valid[a].6.as_deref();
        let bin_b = raw_valid[b].6.as_deref();
        match (bin_a, bin_b) {
            (Some(ba), Some(bb)) => ba.cmp(bb).then_with(|| raw_valid[a].0.cmp(&raw_valid[b].0)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => raw_valid[a].0.cmp(&raw_valid[b].0),
        }
    });
    let mut default_seq = vec![1_i32; raw_valid.len()];
    for (rank, &idx) in order_indices.iter().enumerate() {
        default_seq[idx] = i32::try_from(rank + 1).unwrap_or(i32::MAX);
    }

    let valid = raw_valid
        .into_iter()
        .enumerate()
        .map(
            |(
                idx,
                (
                    line_number,
                    source_order_line_number,
                    product_id,
                    item_ref,
                    description,
                    unit,
                    bin_code,
                    explicit_seq,
                    requested_quantity,
                ),
            )| ValidPickingLine {
                line_number,
                source_order_line_number,
                product_id,
                item_ref,
                description,
                unit,
                bin_code,
                pick_sequence: explicit_seq.unwrap_or(default_seq[idx]),
                requested_quantity,
            },
        )
        .collect();
    Ok(valid)
}

/// A draft may split one order line across bins. Count every split, including
/// rows added in the editor without an explicit sales order line number.
pub(crate) fn allocate_sales_order(
    so: &ConfirmedSalesOrder,
    prior_lines: &[PickingListLine],
    new_lines: &mut [ValidPickingLine],
) -> std::result::Result<(), Refusal> {
    if so.status != "confirmed" {
        return Err(Refusal::SalesOrderNotOpen);
    }
    let mut available = BTreeMap::new();
    for source in &so.lines {
        available.insert(source.line_number, (source, source.balance()));
    }
    // The stored draft is already included in allocated_quantity.
    for old in prior_lines {
        if let Some((_, open)) = old
            .source_order_line_number
            .and_then(|n| available.get_mut(&n))
        {
            *open += old.requested_quantity - old.short_quantity;
        }
    }
    for (index, line) in new_lines.iter_mut().enumerate() {
        let invalid = |message: &str| {
            Refusal::Invalid(vec![crate::FieldError {
                field: "source_order_line_number",
                line: Some(index + 1),
                message: message.into(),
            }])
        };
        let matches = |source: &crate::ConfirmedSalesOrderLine| {
            line.item_ref == source.item_ref
                && line.unit == source.unit
                && line
                    .product_id
                    .is_none_or(|id| Some(id) == source.product_id)
        };
        let number = match line.source_order_line_number {
            Some(number) => number,
            None => {
                let mut candidates = so.lines.iter().filter(|source| matches(source));
                let source = candidates
                    .next()
                    .ok_or_else(|| invalid("must match an item and unit on the order"))?;
                if candidates.next().is_some() {
                    return Err(invalid("Use the original row for this repeated item"));
                }
                source.line_number
            }
        };
        let (source, open) = available
            .get_mut(&number)
            .filter(|(source, _)| matches(source))
            .ok_or_else(|| invalid("must match the item and unit on the order"))?;
        if line.requested_quantity > *open {
            return Err(Refusal::OverAllocatedSalesOrder {
                line_number: number,
                remaining: (*open).max(Decimal::ZERO),
            });
        }
        *open -= line.requested_quantity;
        line.source_order_line_number = Some(number);
        line.product_id = source.product_id;
    }
    Ok(())
}

pub(crate) struct ValidShortPick {
    pub picking_list_line_id: i64,
    pub short_quantity: Decimal,
    pub reason: String,
}

pub(crate) struct ValidPickConfirmation {
    pub allocations: Vec<ValidLotAllocation>,
    pub short_picks: Vec<ValidShortPick>,
}

pub(crate) fn confirm_pick(
    list: &PickingList,
    input: &ConfirmPickInput,
) -> std::result::Result<ValidPickConfirmation, Refusal> {
    if input.allocations.is_empty() && input.short_picks.is_empty() {
        return Err(Refusal::NoLines);
    }
    let targets: Vec<LotAllocationTarget<'_>> = list
        .lines
        .iter()
        .map(|line| LotAllocationTarget {
            id: line.id,
            line_number: line.line_number,
            item_ref: &line.item_ref,
            unit: &line.unit,
            remaining: line.remaining_quantity(),
        })
        .collect();

    let allocations = if input.allocations.is_empty() {
        Vec::new()
    } else {
        let alloc_inputs: Vec<LotAllocationInput<'_>> = input
            .allocations
            .iter()
            .map(|row| LotAllocationInput {
                target_id: row.picking_list_line_id,
                lot_code: &row.lot_code,
                quantity: &row.quantity,
            })
            .collect();
        validate_lot_allocations(
            &targets,
            &alloc_inputs,
            "picking_list_line_id",
            "is not a line on this picking list",
            |line_number, remaining| {
                match list
                    .lines
                    .iter()
                    .find(|l| l.line_number == line_number)
                    .and_then(|l| l.pick_cap())
                {
                    Some(crate::picking_types::PickCap::AlreadyShipped(shipped)) => {
                        Refusal::PickBalanceReduced {
                            line_number,
                            remaining,
                            shipped: Some(shipped),
                        }
                    }
                    Some(_) => Refusal::PickBalanceReduced {
                        line_number,
                        remaining,
                        shipped: None,
                    },
                    None => Refusal::OverPicked {
                        line_number,
                        remaining,
                    },
                }
            },
        )?
    };

    let by_id: HashMap<i64, &crate::PickingListLine> =
        list.lines.iter().map(|l| (l.id, l)).collect();
    let mut checks = Checks::default();
    let mut short_picks = Vec::with_capacity(input.short_picks.len());
    let mut totals_by_line: BTreeMap<i64, Decimal> = BTreeMap::new();
    for alloc in &allocations {
        // Older drafts may have unlinked additions. Allow a short pick to
        // clear one already in progress, but never pick against it.
        if list.sales_order_id.is_some()
            && by_id[&alloc.target_id].source_order_line_number.is_none()
        {
            return Err(Refusal::Invalid(vec![FieldError::new(
                "picking_list_line_id",
                format!(
                    "Edit line {} or mark it short because it has no sales order line",
                    by_id[&alloc.target_id].line_number
                ),
            )]));
        }
        *totals_by_line.entry(alloc.target_id).or_default() += alloc.quantity;
    }

    for (idx, sp) in input.short_picks.iter().enumerate() {
        let line_no = idx + 1;
        let Some(line) = by_id.get(&sp.picking_list_line_id).copied() else {
            checks.line::<()>(
                line_no,
                Err(FieldError::new(
                    "picking_list_line_id",
                    "is not a line on this picking list",
                )),
            );
            continue;
        };
        let qty = checks.line(
            line_no,
            positive_quantity("short_quantity", &sp.short_quantity),
        );
        let reason = checks
            .line(line_no, text("reason", &sp.reason, 500, true))
            .unwrap_or_default();
        if qty > Decimal::ZERO {
            *totals_by_line.entry(line.id).or_default() += qty;
        }
        short_picks.push(ValidShortPick {
            picking_list_line_id: line.id,
            short_quantity: qty,
            reason,
        });
    }
    checks.finish()?;

    for (line_id, delta) in totals_by_line {
        let line = by_id[&line_id];
        let remaining = line.outstanding();
        if delta > remaining {
            return Err(Refusal::OverPicked {
                line_number: line.line_number,
                remaining,
            });
        }
    }

    Ok(ValidPickConfirmation {
        allocations,
        short_picks,
    })
}

pub(crate) struct ValidPackageLine {
    pub line_number: i32,
    pub picking_list_line_id: i64,
    pub picking_allocation_id: i64,
    pub item_ref: String,
    pub description: Option<String>,
    pub unit: String,
    pub lot_code: Option<String>,
    pub quantity: Decimal,
}

pub(crate) struct ValidPackage {
    pub package_number: i32,
    pub package_type: String,
    pub gross_weight: Option<Decimal>,
    pub net_weight: Option<Decimal>,
    pub weight_unit: Option<String>,
    pub length: Option<Decimal>,
    pub width: Option<Decimal>,
    pub height: Option<Decimal>,
    pub dimension_unit: Option<String>,
    pub notes: Option<String>,
    pub lines: Vec<ValidPackageLine>,
}

fn optional_positive(field: &'static str, raw: &str) -> crate::validate::Check<Option<Decimal>> {
    if raw.trim().is_empty() {
        Ok(None)
    } else {
        positive_quantity(field, raw).map(Some)
    }
}

/// Validates packing packages against available (unpacked + optionally released
/// from the current draft packing list) picking allocations.
pub(crate) fn packing_packages(
    allocations: &[PickingAllocation],
    released_by_alloc: &BTreeMap<i64, Decimal>,
    inputs: &[NewPackingPackage],
) -> std::result::Result<Vec<ValidPackage>, Refusal> {
    if inputs.is_empty() {
        return Err(Refusal::NoPackages);
    }
    let alloc_by_id: HashMap<i64, &PickingAllocation> =
        allocations.iter().map(|a| (a.id, a)).collect();
    let mut checks = Checks::default();
    let mut totals_by_alloc: BTreeMap<i64, Decimal> = BTreeMap::new();
    let mut valid_packages = Vec::with_capacity(inputs.len());

    for (pidx, pkg) in inputs.iter().enumerate() {
        let pkg_no = pidx + 1;
        let package_type = checks
            .line(pkg_no, text("package_type", &pkg.package_type, 64, true))
            .unwrap_or_default();
        let gross_weight =
            checks.line(pkg_no, optional_positive("gross_weight", &pkg.gross_weight));
        let net_weight = checks.line(pkg_no, optional_positive("net_weight", &pkg.net_weight));
        let weight_unit = checks.line(pkg_no, text("weight_unit", &pkg.weight_unit, 16, false));
        if (gross_weight.is_some() || net_weight.is_some()) && weight_unit.is_none() {
            checks.line::<()>(
                pkg_no,
                Err(FieldError::new(
                    "weight_unit",
                    "is required when weight is entered",
                )),
            );
        }
        if let (Some(gross), Some(net)) = (gross_weight, net_weight) {
            if net > gross {
                checks.line::<()>(
                    pkg_no,
                    Err(FieldError::new("net_weight", "cannot exceed gross weight")),
                );
            }
        }
        let length = checks.line(pkg_no, optional_positive("length", &pkg.length));
        let width = checks.line(pkg_no, optional_positive("width", &pkg.width));
        let height = checks.line(pkg_no, optional_positive("height", &pkg.height));
        let dimension_unit = checks.line(
            pkg_no,
            text("dimension_unit", &pkg.dimension_unit, 16, false),
        );
        if (length.is_some() || width.is_some() || height.is_some()) && dimension_unit.is_none() {
            checks.line::<()>(
                pkg_no,
                Err(FieldError::new(
                    "dimension_unit",
                    "is required when dimensions are entered",
                )),
            );
        }
        let notes = checks.line(pkg_no, text("notes", &pkg.notes, 500, false));
        if pkg.lines.is_empty() {
            checks.line::<()>(
                pkg_no,
                Err(FieldError::new(
                    "lines",
                    "must include at least one packed item",
                )),
            );
        }
        let mut valid_lines = Vec::with_capacity(pkg.lines.len());
        for (lidx, line) in pkg.lines.iter().enumerate() {
            let Some(alloc) = alloc_by_id.get(&line.picking_allocation_id).copied() else {
                checks.line::<()>(
                    pkg_no,
                    Err(FieldError::new(
                        "picking_allocation_id",
                        "is not a picked allocation on this picking list",
                    )),
                );
                continue;
            };
            let qty = checks.line(pkg_no, positive_quantity("quantity", &line.quantity));
            if qty > Decimal::ZERO {
                *totals_by_alloc.entry(alloc.id).or_default() += qty;
            }
            valid_lines.push(ValidPackageLine {
                line_number: i32::try_from(lidx + 1).unwrap_or(i32::MAX),
                picking_list_line_id: alloc.picking_list_line_id,
                picking_allocation_id: alloc.id,
                item_ref: alloc.item_ref.clone(),
                description: alloc.description.clone(),
                unit: alloc.unit.clone(),
                lot_code: alloc.lot_code.clone(),
                quantity: qty,
            });
        }
        valid_packages.push(ValidPackage {
            package_number: i32::try_from(pkg_no).unwrap_or(i32::MAX),
            package_type,
            gross_weight,
            net_weight,
            weight_unit,
            length,
            width,
            height,
            dimension_unit,
            notes,
            lines: valid_lines,
        });
    }
    checks.finish()?;

    for (alloc_id, packing_qty) in totals_by_alloc {
        let alloc = alloc_by_id[&alloc_id];
        let released = released_by_alloc
            .get(&alloc_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let available = alloc.unpacked_quantity() + released;
        if packing_qty > available {
            return Err(Refusal::OverPacked {
                allocation_id: alloc_id,
                remaining: available,
            });
        }
    }

    Ok(valid_packages)
}
