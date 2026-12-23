//! Base Templates print contract for Supply Chain Warehouse picking lists.
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_templates::{
    PrintContract, PrintDefault, PrintFacts, PrintField, PrintKind, PrintValue, PRINT_CATALOGUE,
};
use rust_decimal::Decimal;

pub(crate) const KEY: &str = "supply_chain.warehouse.picking_list";

const fn field(
    id: &'static str,
    labels: &'static [(&'static str, &'static str)],
    kind: PrintKind,
    sample: PrintValue<'static>,
) -> PrintField {
    PrintField {
        id,
        labels,
        kind,
        optional: false,
        required_output: true,
        sample,
    }
}

const fn text(
    id: &'static str,
    labels: &'static [(&'static str, &'static str)],
    sample: &'static str,
) -> PrintField {
    field(id, labels, PrintKind::Text, PrintValue::Text(sample))
}

const COLUMNS: &[PrintField] = &[
    field(
        "seq",
        &[("en", "Seq"), ("ms", "Turutan")],
        PrintKind::Integer,
        PrintValue::Integer(1),
    ),
    PrintField {
        optional: true,
        ..text("bin", &[("en", "Bin"), ("ms", "Rak")], "A-01-03")
    },
    text(
        "item",
        &[("en", "Item"), ("ms", "Item")],
        "SKU-100 - Sample item",
    ),
    text("unit", &[("en", "Unit"), ("ms", "Unit")], "pcs"),
    field(
        "requested",
        &[("en", "Requested"), ("ms", "Diminta")],
        PrintKind::Decimal,
        PrintValue::Decimal(Decimal::from_parts(20, 0, 0, false, 0)),
    ),
    field(
        "picked",
        &[("en", "Picked"), ("ms", "Dikutip")],
        PrintKind::Decimal,
        PrintValue::Decimal(Decimal::from_parts(12, 0, 0, false, 0)),
    ),
    field(
        "remaining",
        &[("en", "Remaining"), ("ms", "Baki")],
        PrintKind::Decimal,
        PrintValue::Decimal(Decimal::from_parts(8, 0, 0, false, 0)),
    ),
    PrintField {
        optional: true,
        ..text(
            "short_reason",
            &[("en", "Short reason"), ("ms", "Sebab kurang")],
            "Backordered",
        )
    },
];

const ROW: PrintFacts<'static> = &[
    ("seq", COLUMNS[0].sample),
    ("bin", COLUMNS[1].sample),
    ("item", COLUMNS[2].sample),
    ("unit", COLUMNS[3].sample),
    ("requested", COLUMNS[4].sample),
    ("picked", COLUMNS[5].sample),
    ("remaining", COLUMNS[6].sample),
    ("short_reason", COLUMNS[7].sample),
];

pub(crate) static CONTRACT: PrintContract = PrintContract {
    key: KEY,
    label: "Picking list",
    version: "1",
    states: &["draft", "in_progress", "picked", "packed", "cancelled"],
    fields: &[
        text(
            "number",
            &[("en", "Picking list"), ("ms", "Senarai kutipan")],
            "PKL-9",
        ),
        text(
            "status",
            &[("en", "Status"), ("ms", "Status")],
            "In progress",
        ),
        text(
            "warehouse",
            &[("en", "Warehouse"), ("ms", "Gudang")],
            "MAIN-WH",
        ),
        PrintField {
            optional: true,
            ..text(
                "sales_order",
                &[("en", "Sales order"), ("ms", "Pesanan jualan")],
                "SO-42",
            )
        },
        PrintField {
            optional: true,
            ..text(
                "customer",
                &[("en", "Customer"), ("ms", "Pelanggan")],
                "C001",
            )
        },
        PrintField {
            optional: true,
            required_output: false,
            ..text(
                "reference",
                &[("en", "Reference"), ("ms", "Rujukan")],
                "Wave 1 outbound",
            )
        },
        PrintField {
            optional: true,
            required_output: false,
            ..text(
                "notes",
                &[("en", "Notes"), ("ms", "Nota")],
                "Pick fragile items last",
            )
        },
        text(
            "line_summary",
            &[("en", "Lines"), ("ms", "Baris")],
            "2 lines",
        ),
        field(
            "lines",
            &[("en", "Pick lines"), ("ms", "Baris kutipan")],
            PrintKind::Rows(COLUMNS),
            PrintValue::Rows(&[ROW]),
        ),
    ],
    base_language: "en",
    defaults: &[
        PrintDefault {
            language: "en",
            version: "1",
            layout: include_str!("../prints/picking_list.en.json"),
        },
        PrintDefault {
            language: "ms",
            version: "1",
            layout: include_str!("../prints/picking_list.ms.json"),
        },
    ],
};

inventory::submit! {
    Contribution::new(
        PRINT_CATALOGUE,
        KEY,
        Provenance {
            module: crate::MODULE,
            source: file!(),
            line: line!(),
        },
        &CONTRACT,
    )
}
