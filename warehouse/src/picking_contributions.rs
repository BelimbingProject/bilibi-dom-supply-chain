//! Grid, Search, Records, Menu, Routes and Download contributions for picking and packing lists.
use crate::contributions::{PAGES, VIEW};
use crate::MODULE;
use bilibi_database::Error;
use bilibi_grid::{Field, FieldType, GridContribution, Source, TableDecl};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{Access, CompanyScope, Download, Method, Route, DOWNLOADS, ROUTES},
    Contribution, Provenance,
};
use bilibi_tenancy::{ProofClient, ProofFuture, ReadClient, Scope};
use std::collections::BTreeSet;

pub const PICKING_LIST_RECORD_KIND: &str = "supply_chain.warehouse.picking_list";
pub const PACKING_LIST_RECORD_KIND: &str = "supply_chain.warehouse.packing_list";

const PICKING_LIST_TABLE: &str = "supply_chain_warehouse_picking_lists";
const PACKING_LIST_TABLE: &str = "supply_chain_warehouse_packing_lists";

pub(crate) const PICKING_LISTS_PATH: &str = "/supply-chain/picking-lists";
pub(crate) const PICKING_LIST_PATH: &str = "/supply-chain/picking-lists/{id}";
pub(crate) const PICKING_LIST_PDF_PATH: &str = "/supply-chain/picking-lists/{id}/pdf";
pub(crate) const PACKING_LISTS_PATH: &str = "/supply-chain/packing-lists";
pub(crate) const PACKING_LIST_PATH: &str = "/supply-chain/packing-lists/{id}";
pub(crate) const PACKING_LIST_PDF_PATH: &str = "/supply-chain/packing-lists/{id}/pdf";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! {
    Contribution::new(
        ROUTES,
        "supply_chain/warehouse.picking_lists",
        provenance!(),
        &Route {
            company_scope: CompanyScope::Tenant,
            method: Method::Get,
            path: PICKING_LISTS_PATH,
            service: PAGES,
            operation: "picking_lists",
            access: Access::Capability(VIEW),
            framed: true,
        },
    )
}

inventory::submit! {
    Contribution::new(
        ROUTES,
        "supply_chain/warehouse.picking_list",
        provenance!(),
        &Route {
            company_scope: CompanyScope::Tenant,
            method: Method::Get,
            path: PICKING_LIST_PATH,
            service: PAGES,
            operation: "picking_list",
            access: Access::Capability(VIEW),
            framed: true,
        },
    )
}

inventory::submit! {
    Contribution::new(
        ROUTES,
        "supply_chain/warehouse.packing_lists",
        provenance!(),
        &Route {
            company_scope: CompanyScope::Tenant,
            method: Method::Get,
            path: PACKING_LISTS_PATH,
            service: PAGES,
            operation: "packing_lists",
            access: Access::Capability(VIEW),
            framed: true,
        },
    )
}

inventory::submit! {
    Contribution::new(
        ROUTES,
        "supply_chain/warehouse.packing_list",
        provenance!(),
        &Route {
            company_scope: CompanyScope::Tenant,
            method: Method::Get,
            path: PACKING_LIST_PATH,
            service: PAGES,
            operation: "packing_list",
            access: Access::Capability(VIEW),
            framed: true,
        },
    )
}

inventory::submit! {
    Contribution::new(
        DOWNLOADS,
        "supply_chain/warehouse.picking_list_pdf",
        provenance!(),
        &Download {
            path: PICKING_LIST_PDF_PATH,
            service: crate::picking_print::SERVICE,
            operation: "picking_list_pdf",
            access: Access::Capability(VIEW),
        },
    )
}

inventory::submit! {
    Contribution::new(
        DOWNLOADS,
        "supply_chain/warehouse.packing_list_pdf",
        provenance!(),
        &Download {
            path: PACKING_LIST_PDF_PATH,
            service: crate::packing_print::SERVICE,
            operation: "packing_list_pdf",
            access: Access::Capability(VIEW),
        },
    )
}

bilibi_menu::contribute!(
    "supply_chain/warehouse",
    MenuItem::page(
        "supply_chain.picking_lists",
        "Picking lists",
        PICKING_LISTS_PATH
    )
    .under("supply_chain.warehouse")
    .requires(Requirement::Capability(VIEW))
    .order(29)
);

bilibi_menu::contribute!(
    "supply_chain/warehouse",
    MenuItem::page(
        "supply_chain.packing_lists",
        "Packing lists",
        PACKING_LISTS_PATH
    )
    .under("supply_chain.warehouse")
    .requires(Requirement::Capability(VIEW))
    .order(30)
);

static PICKING_GRID: GridContribution = GridContribution {
    tables: &[TableDecl::new(
        PICKING_LIST_TABLE,
        "Picking lists",
        VIEW,
        Source::company(
            "SELECT id, company_id, ('PKL-' || picking_number::text) AS label, \
             warehouse_location_code, sales_order_number, customer_code, \
             status, updated_at, search_vector \
             FROM supply_chain_warehouse_picking_lists \
             WHERE tenant_id=$1 AND company_id=$3 \
             AND ($2::bigint=0 OR company_id IN (\
               SELECT d.company_id FROM user_desks d \
               JOIN users u ON u.tenant_id=d.tenant_id AND u.id=d.user_id \
               WHERE d.tenant_id=$1 AND u.id=$2 AND u.kind='staff' AND u.deleted_at IS NULL\
             ))",
        ),
        "id",
        &[
            Field::new("id", "ID", FieldType::Integer).protected(),
            Field::new("company_id", "Company ID", FieldType::Integer).protected(),
            Field::new("label", "Number", FieldType::String).protected(),
            Field::new("warehouse_location_code", "Warehouse", FieldType::String).protected(),
            Field::new("sales_order_number", "Sales order", FieldType::String),
            Field::new("customer_code", "Customer", FieldType::String),
            Field::new("status", "Status", FieldType::String).protected(),
            Field::new("updated_at", "Updated", FieldType::DateTime).protected(),
            Field::new("search_vector", "Search terms", FieldType::String).hidden(),
        ],
    )
    .label_field("label")
    .record_types(&[PICKING_LIST_RECORD_KIND])
    .list_address(PICKING_LISTS_PATH)],
    record_fields: &[],
    links: &[],
};

bilibi_grid::contribute!(
    "supply_chain/warehouse",
    "supply_chain/warehouse.picking_lists.grid",
    &PICKING_GRID
);

static PICKING_SEARCH: bilibi_search::Searchable = bilibi_search::Searchable::new(
    PICKING_LIST_TABLE,
    "label",
    "search_vector",
    PICKING_LIST_PATH,
)
.subtitle(&["warehouse_location_code", "sales_order_number"])
.state("status", &["cancelled", "packed"])
.updated("updated_at");

bilibi_search::contribute!(
    "supply_chain/warehouse",
    "supply_chain/warehouse.picking_lists.search",
    &PICKING_SEARCH
);

static PACKING_GRID: GridContribution = GridContribution {
    tables: &[TableDecl::new(
        PACKING_LIST_TABLE,
        "Packing lists",
        VIEW,
        Source::company(
            "SELECT id, company_id, ('PKG-' || packing_number::text) AS label, \
             warehouse_location_code, sales_order_number, customer_code, \
             status, updated_at, search_vector \
             FROM supply_chain_warehouse_packing_lists \
             WHERE tenant_id=$1 AND company_id=$3 \
             AND ($2::bigint=0 OR company_id IN (\
               SELECT d.company_id FROM user_desks d \
               JOIN users u ON u.tenant_id=d.tenant_id AND u.id=d.user_id \
               WHERE d.tenant_id=$1 AND u.id=$2 AND u.kind='staff' AND u.deleted_at IS NULL\
             ))",
        ),
        "id",
        &[
            Field::new("id", "ID", FieldType::Integer).protected(),
            Field::new("company_id", "Company ID", FieldType::Integer).protected(),
            Field::new("label", "Number", FieldType::String).protected(),
            Field::new("warehouse_location_code", "Warehouse", FieldType::String).protected(),
            Field::new("sales_order_number", "Sales order", FieldType::String),
            Field::new("customer_code", "Customer", FieldType::String),
            Field::new("status", "Status", FieldType::String).protected(),
            Field::new("updated_at", "Updated", FieldType::DateTime).protected(),
            Field::new("search_vector", "Search terms", FieldType::String).hidden(),
        ],
    )
    .label_field("label")
    .record_types(&[PACKING_LIST_RECORD_KIND])
    .list_address(PACKING_LISTS_PATH)],
    record_fields: &[],
    links: &[],
};

bilibi_grid::contribute!(
    "supply_chain/warehouse",
    "supply_chain/warehouse.packing_lists.grid",
    &PACKING_GRID
);

static PACKING_SEARCH: bilibi_search::Searchable = bilibi_search::Searchable::new(
    PACKING_LIST_TABLE,
    "label",
    "search_vector",
    PACKING_LIST_PATH,
)
.subtitle(&["warehouse_location_code", "sales_order_number"])
.state("status", &["cancelled", "packed"])
.updated("updated_at");

bilibi_search::contribute!(
    "supply_chain/warehouse",
    "supply_chain/warehouse.packing_lists.search",
    &PACKING_SEARCH
);

struct TableRecordOwner {
    table: &'static str,
}

impl bilibi_records::RecordOwner for TableRecordOwner {
    fn authorize<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        id: &'a str,
    ) -> ProofFuture<'a, bilibi_records::Access> {
        Box::pin(async move {
            let Some(id) = id.parse::<i64>().ok().filter(|id| *id > 0) else {
                return Ok(bilibi_records::Access::NotFound);
            };
            let sql = format!(
                "SELECT company_id FROM {} WHERE tenant_id=$1 AND id=$2",
                self.table
            );
            let Some(row) = client.query_opt(&sql, &[&scope.tenant(), &id]).await? else {
                return Ok(bilibi_records::Access::NotFound);
            };
            match crate::authorize(client, scope, row.get(0), VIEW).await {
                Ok(_) => Ok(bilibi_records::Access::Readable),
                Err(Error::Forbidden) => Ok(bilibi_records::Access::Forbidden),
                Err(Error::NotFound) => Ok(bilibi_records::Access::NotFound),
                Err(error) => Err(error),
            }
        })
    }

    fn authorize_many<'a>(
        &'a self,
        client: &'a dyn ReadClient,
        scope: &'a Scope,
        ids: &'a [String],
    ) -> ProofFuture<'a, BTreeSet<String>> {
        Box::pin(async move {
            let parsed: Vec<i64> = ids
                .iter()
                .filter_map(|id| id.parse::<i64>().ok().filter(|id| *id > 0))
                .collect();
            if parsed.is_empty() {
                return Ok(BTreeSet::new());
            }
            let sql = format!(
                "SELECT id, company_id FROM {} WHERE tenant_id=$1 AND id = ANY($2)",
                self.table
            );
            let rows = client.query(&sql, &[&scope.tenant(), &parsed]).await?;
            let mut company_ok: std::collections::HashMap<i64, bool> =
                std::collections::HashMap::new();
            let mut allowed = BTreeSet::new();
            for row in rows {
                let id: i64 = row.get(0);
                let company_id: i64 = row.get(1);
                let ok = if let Some(&cached) = company_ok.get(&company_id) {
                    cached
                } else {
                    let decision = match crate::authorize(client, scope, company_id, VIEW).await {
                        Ok(()) => true,
                        Err(Error::Forbidden | Error::NotFound) => false,
                        Err(error) => return Err(error),
                    };
                    company_ok.insert(company_id, decision);
                    decision
                };
                if ok {
                    allowed.insert(id.to_string());
                }
            }
            Ok(allowed)
        })
    }
}

static PICKING_RECORD_OWNER: TableRecordOwner = TableRecordOwner {
    table: PICKING_LIST_TABLE,
};
static PACKING_RECORD_OWNER: TableRecordOwner = TableRecordOwner {
    table: PACKING_LIST_TABLE,
};

bilibi_records::declare!(
    "supply_chain/warehouse",
    bilibi_records::RecordKind::new(
        PICKING_LIST_RECORD_KIND,
        PICKING_LIST_TABLE,
        &PICKING_RECORD_OWNER
    )
    .page(PICKING_LIST_PATH)
);

bilibi_records::declare!(
    "supply_chain/warehouse",
    bilibi_records::RecordKind::new(
        PACKING_LIST_RECORD_KIND,
        PACKING_LIST_TABLE,
        &PACKING_RECORD_OWNER
    )
    .page(PACKING_LIST_PATH)
);
