//! What the History of each Warehouse page lists, and who may see it: a person
//! who may open the page and change something on it, in the company that owns
//! the record. `base/audit_views` asks again on every read, so the address is
//! checked as request input and picks no kind or permission.
use crate::{
    contributions::PAGES, CONFIGURE, DEFAULT_PICKING_LOCATION_KEY, IN_TRANSIT_LOCATION_KEY, MANAGE,
    PACK, PICK, PICKING_MANAGE, RECEIVE, SHIP, VIEW,
};
use bilibi_authz::history::{HistoryOwner, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Result};
use bilibi_tenancy::{NamedOrganisation, ProofFuture, ReadClient, Scope};
use std::collections::BTreeMap;

/// The companies where the reader has a desk and may open the page and, unless
/// an auditor, holds one of the permissions the changes need.
async fn companies(
    client: &dyn ReadClient,
    scope: &Scope,
    reader: Reader,
    edit: &[&str],
) -> Result<Vec<NamedOrganisation>> {
    let mut companies = bilibi_company::work_companies(client, scope, &[VIEW]).await?;
    if reader == Reader::Editor {
        let editable = bilibi_company::work_companies(client, scope, edit).await?;
        companies.retain(|company| editable.iter().any(|other| other.id == company.id));
    }
    Ok(companies)
}

/// Lines and other rows a record's page saves with it.
struct Part {
    kind: &'static str,
    title: &'static str,
    name: &'static [&'static str],
    /// The table of the rows, for changes to them that do not name the record.
    /// It names the record in a column of the same name.
    rows: Option<&'static str>,
}

/// The History of one record's page.
struct Record {
    table: &'static str,
    edit: &'static [&'static str],
    kind: &'static str,
    title: &'static str,
    number: &'static str,
    /// The field of each part's changes that names the record.
    record: &'static str,
    parts: &'static [Part],
    /// Values the page does not show.
    hidden: &'static [&'static str],
}

impl HistoryOwner for Record {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(id) = address.get("id").and_then(|id| id.parse::<i64>().ok()) else {
                return Ok(None);
            };
            let client = db.get().await?;
            let Some(row) = client
                .query_opt(
                    &format!(
                        "SELECT company_id FROM {} WHERE tenant_id=$1 AND id=$2",
                        self.table
                    ),
                    &[&scope.tenant(), &id],
                )
                .await?
            else {
                return Ok(None);
            };
            let company: i64 = row.get(0);
            if !companies(&**client, scope, reader, self.edit)
                .await?
                .iter()
                .any(|editable| editable.id.get() == company)
            {
                return Ok(None);
            }
            let mut sets = vec![TrailSet::new(self.kind, self.title, &[self.number]).of(id)];
            for part in self.parts {
                let set = TrailSet::new(part.kind, part.title, part.name);
                sets.push(set.clone().holding(self.record, id));
                if let Some(table) = part.rows {
                    let rows = client
                        .query(
                            &format!(
                                "SELECT id FROM {table} \
                                 WHERE tenant_id=$1 AND company_id=$2 AND {}=$3",
                                self.record
                            ),
                            &[&scope.tenant(), &company, &id],
                        )
                        .await?;
                    sets.extend(rows.iter().map(|row| set.clone().of(row.get::<_, i64>(0))));
                }
            }
            Ok(Trail::sets(sets).map(|trail| trail.hiding(self.hidden)))
        })
    }
}

/// A location code a list page sets for a company.
struct Setting {
    key: &'static str,
    title: &'static str,
}

impl HistoryOwner for Setting {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let client = db.get().await?;
            let companies = companies(&**client, scope, reader, &[CONFIGURE]).await?;
            let sets = companies
                .iter()
                .map(|company| {
                    // A reader of several companies is told which one changed.
                    let title = if companies.len() > 1 {
                        format!("{} · {}", self.title, company.name)
                    } else {
                        self.title.to_owned()
                    };
                    TrailSet::new("base/settings", title, &[])
                        .holding("key", self.key)
                        .holding("scope", "company")
                        .holding("scope_id", company.id.get())
                })
                .collect();
            Ok(Trail::sets(sets))
        })
    }
}

bilibi_authz::page_history!(
    "supply_chain/warehouse",
    PAGES,
    ["orders"],
    Shows::Owner {
        owner: &Setting {
            key: IN_TRANSIT_LOCATION_KEY,
            title: "In-transit location",
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/warehouse",
    PAGES,
    ["picking_lists"],
    Shows::Owner {
        owner: &Setting {
            key: DEFAULT_PICKING_LOCATION_KEY,
            title: "Default picking location",
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/warehouse",
    PAGES,
    ["order"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_warehouse_transfer_orders",
            edit: &[MANAGE, SHIP, RECEIVE],
            kind: "supply_chain_warehouse_transfer_order",
            title: "Transfer order",
            number: "transfer_number",
            record: "transfer_order_id",
            parts: &[
                Part {
                    kind: "supply_chain_warehouse_transfer_order_line",
                    title: "Line",
                    name: &["line_number", "item_ref"],
                    // Audit values written before lines named their order.
                    rows: Some("supply_chain_warehouse_transfer_order_lines"),
                },
                Part {
                    kind: "supply_chain_warehouse_transfer_shipment",
                    title: "Shipment",
                    name: &["shipment_number"],
                    rows: None,
                },
                Part {
                    kind: "supply_chain_warehouse_transfer_receipt",
                    title: "Receipt",
                    name: &["receipt_number"],
                    rows: None,
                },
            ],
            hidden: &["rule_revision", "company_id"],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/warehouse",
    PAGES,
    ["picking_list"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_warehouse_picking_lists",
            edit: &[PICKING_MANAGE, PICK, PACK],
            kind: "picking_list",
            title: "Picking list",
            number: "picking_number",
            record: "picking_list_id",
            parts: &[
                Part {
                    kind: "picking_list_line",
                    title: "Line",
                    name: &["line_number", "item_ref"],
                    // Audit values written before lines named their list.
                    rows: Some("supply_chain_warehouse_picking_list_lines"),
                },
                Part {
                    kind: "picking_allocation",
                    title: "Pick",
                    name: &["pick_number", "item_ref"],
                    rows: None,
                },
            ],
            hidden: &[
                "revision",
                "product_id",
                "sales_order_id",
                "picking_list_line_id",
            ],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/warehouse",
    PAGES,
    ["packing_list"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_warehouse_packing_lists",
            edit: &[PICKING_MANAGE, PACK],
            kind: "packing_list",
            title: "Packing list",
            number: "packing_number",
            record: "packing_list_id",
            parts: &[
                Part {
                    kind: "packing_package",
                    title: "Package",
                    name: &["package_number"],
                    rows: Some("supply_chain_warehouse_packing_packages"),
                },
                Part {
                    kind: "packing_package_line",
                    title: "Package line",
                    name: &["item_ref"],
                    // Audit values written before lines named their list.
                    rows: Some("supply_chain_warehouse_packing_package_lines"),
                },
            ],
            hidden: &[
                "revision",
                "sales_order_id",
                "picking_list_id",
                "picking_allocation_id",
                "package_id",
                "matched_delivery_id",
            ],
        },
        query: &[],
    }
);
