//! What the History of each Receiving page lists, and who may see it: a
//! person who may open the page and change something on it, in the company
//! that owns the record. `base/audit_views` asks again on every read, so the
//! address is checked as request input and picks no kind or permission.
use crate::{
    contributions::PAGES, CONFIGURE, MANAGE_COSTS, MANAGE_RECEIPTS, POST_COSTS, POST_RECEIPTS,
    VIEW, VIEW_COSTS,
};
use bilibi_authz::history::{HistoryOwner, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Result};
use bilibi_tenancy::{NamedOrganisation, ProofFuture, ReadClient, Scope};
use std::collections::BTreeMap;

/// How many tolerance changes of one company the panel looks through, newest
/// first. It lists 50 changes, so none it could list is left out.
const RECENT: i64 = 50;

/// The companies where the reader has a desk and may open the page and, unless
/// an auditor, holds one of the permissions the changes need.
async fn companies(
    client: &dyn ReadClient,
    scope: &Scope,
    reader: Reader,
    view: &str,
    edit: &[&str],
) -> Result<Vec<NamedOrganisation>> {
    let mut companies = bilibi_company::work_companies(client, scope, &[view]).await?;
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
    /// The field of each change that names the record.
    record: &'static str,
    /// The table of the rows, for changes to them that do not name the record.
    /// It names the record in a column of the same name.
    rows: Option<&'static str>,
}

/// The History of one record's page.
struct Record {
    table: &'static str,
    view: &'static str,
    edit: &'static [&'static str],
    kind: &'static str,
    title: &'static str,
    number: &'static str,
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
            if !companies(&**client, scope, reader, self.view, self.edit)
                .await?
                .iter()
                .any(|editable| editable.id.get() == company)
            {
                return Ok(None);
            }
            let mut sets = vec![TrailSet::new(self.kind, self.title, &[self.number]).of(id)];
            for part in self.parts {
                let set = TrailSet::new(part.kind, part.title, part.name);
                sets.push(set.clone().holding(part.record, id));
                if let Some(table) = part.rows {
                    let rows = client
                        .query(
                            &format!(
                                "SELECT id FROM {table} \
                                 WHERE tenant_id=$1 AND company_id=$2 AND {}=$3",
                                part.record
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

/// The over-receipt tolerance the list page sets for a company.
struct Tolerance;

impl HistoryOwner for Tolerance {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let client = db.get().await?;
            let companies = companies(&**client, scope, reader, VIEW, &[CONFIGURE]).await?;
            let mut sets = Vec::new();
            for company in &companies {
                // A reader of several companies is told which one changed.
                let title = if companies.len() > 1 {
                    format!("Over-receipt tolerance · {}", company.name)
                } else {
                    "Over-receipt tolerance".to_owned()
                };
                let rows = client
                    .query(
                        "SELECT id FROM supply_chain_receiving_settings \
                         WHERE tenant_id=$1 AND company_id=$2 ORDER BY id DESC LIMIT $3",
                        &[&scope.tenant(), &company.id.get(), &RECENT],
                    )
                    .await?;
                sets.extend(rows.iter().map(|row| {
                    TrailSet::new("supply_chain.receiving.setting", title.clone(), &[])
                        .of(row.get::<_, i64>(0))
                        .overriding()
                }));
            }
            Ok(Trail::sets(sets)
                .map(|trail| trail.hiding(&["set_by_user_id", "set_by_impersonator_id"])))
        })
    }
}

bilibi_authz::page_history!(
    "supply_chain/receiving",
    PAGES,
    ["receipts"],
    Shows::Owner {
        owner: &Tolerance,
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/receiving",
    PAGES,
    ["receipt"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_receiving_receipts",
            view: VIEW,
            edit: &[MANAGE_RECEIPTS, POST_RECEIPTS],
            kind: "supply_chain.receiving.receipt",
            title: "Goods receipt",
            number: "receipt_number",
            parts: &[
                Part {
                    kind: "supply_chain.receiving.receipt_line",
                    title: "Line",
                    name: &["line_number", "description"],
                    record: "receipt_id",
                    // Audit values written before lines named their receipt.
                    rows: Some("supply_chain_receiving_receipt_lines"),
                },
                Part {
                    kind: "supply_chain.receiving.receipt_attachment",
                    title: "Attachment",
                    name: &["name"],
                    record: "receipt_id",
                    rows: None,
                },
            ],
            // The receipt page shows no cost.
            hidden: &[
                "unit_price",
                "public_id",
                "order_line_id",
                "created_by_user_id",
                "created_by_impersonator_id",
                "posted_by_user_id",
                "posted_by_impersonator_id",
                // Stored as seconds since 1970; the entry already says when.
                "posted_at",
                "cancelled_at",
            ],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/receiving",
    PAGES,
    ["landed_cost"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_receiving_landed_costs",
            view: VIEW_COSTS,
            edit: &[MANAGE_COSTS, POST_COSTS],
            kind: "supply_chain.receiving.landed_cost",
            title: "Landed cost",
            number: "landed_cost_number",
            parts: &[Part {
                kind: "supply_chain.receiving.landed_cost_charge",
                title: "Charge",
                name: &["line_number", "description"],
                record: "landed_cost_id",
                rows: None,
            }],
            hidden: &["created_by_user_id", "posted_by_user_id", "rate_path"],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/receiving",
    PAGES,
    ["receive", "landed_costs"],
    Shows::None("Creates records here; each row opens a page with the History of that record.")
);
