//! Base Templates print contract for Supply Chain Warehouse packing lists.
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_templates::{
    PrintContract, PrintDefault, PrintFacts, PrintField, PrintKind, PrintValue, PRINT_CATALOGUE,
};
use jiff::civil::date;
use rust_decimal::Decimal;

pub(crate) const KEY: &str = "supply_chain.warehouse.packing_list";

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
        "package",
        &[("en", "Pkg #"), ("ms", "Bungkusan #")],
        PrintKind::Integer,
        PrintValue::Integer(1),
    ),
    text("package_type", &[("en", "Type"), ("ms", "Jenis")], "Carton"),
    text(
        "item",
        &[("en", "Item"), ("ms", "Item")],
        "SKU-100 - Sample item",
    ),
    PrintField {
        optional: true,
        ..text("lot", &[("en", "Lot"), ("ms", "Lot")], "LOT-2026-01")
    },
    field(
        "quantity",
        &[("en", "Qty"), ("ms", "Kuantiti")],
        PrintKind::Decimal,
        PrintValue::Decimal(Decimal::from_parts(10, 0, 0, false, 0)),
    ),
    text("unit", &[("en", "Unit"), ("ms", "Unit")], "pcs"),
    PrintField {
        optional: true,
        ..text(
            "weights",
            &[("en", "Gross / Net"), ("ms", "Kasar / Bersih")],
            "12.5 / 11.8 kg",
        )
    },
    PrintField {
        optional: true,
        ..text(
            "dimensions",
            &[("en", "Dimensions"), ("ms", "Dimensi")],
            "40 x 30 x 25 cm",
        )
    },
];

const ROW: PrintFacts<'static> = &[
    ("package", COLUMNS[0].sample),
    ("package_type", COLUMNS[1].sample),
    ("item", COLUMNS[2].sample),
    ("lot", COLUMNS[3].sample),
    ("quantity", COLUMNS[4].sample),
    ("unit", COLUMNS[5].sample),
    ("weights", COLUMNS[6].sample),
    ("dimensions", COLUMNS[7].sample),
];

pub(crate) static CONTRACT: PrintContract = PrintContract {
    key: KEY,
    label: "Packing list",
    version: "1",
    states: &["draft", "packed", "cancelled"],
    fields: &[
        text(
            "number",
            &[("en", "Packing list"), ("ms", "Senarai pembungkusan")],
            "PKG-14",
        ),
        text("status", &[("en", "Status"), ("ms", "Status")], "Packed"),
        PrintField {
            optional: true,
            ..field(
                "packed_date",
                &[
                    ("en", "Packed date (UTC)"),
                    ("ms", "Tarikh dibungkus (UTC)"),
                ],
                PrintKind::Date,
                PrintValue::Date(date(2026, 11, 15)),
            )
        },
        text(
            "picking_list",
            &[("en", "Picking list"), ("ms", "Senarai kutipan")],
            "PKL-9",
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
        text(
            "ship_to",
            &[("en", "Ship to"), ("ms", "Alamat penghantaran")],
            "Unit 14\nExample Trade Centre\nSelangor",
        ),
        PrintField {
            optional: true,
            required_output: false,
            ..text(
                "reference",
                &[("en", "Reference"), ("ms", "Rujukan")],
                "Dock 2 outbound",
            )
        },
        text(
            "package_summary",
            &[("en", "Packages"), ("ms", "Bungkusan")],
            "2 package(s)",
        ),
        field(
            "lines",
            &[("en", "Packed items"), ("ms", "Item dibungkus")],
            PrintKind::Rows(COLUMNS),
            PrintValue::Rows(&[ROW]),
        ),
    ],
    base_language: "en",
    defaults: &[
        PrintDefault {
            language: "en",
            version: "1",
            layout: include_str!("../prints/packing_list.en.json"),
        },
        PrintDefault {
            language: "ms",
            version: "1",
            layout: include_str!("../prints/packing_list.ms.json"),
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
