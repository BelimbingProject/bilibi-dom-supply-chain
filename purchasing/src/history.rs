//! What the History of each Purchasing page lists, and who may see it: a
//! person who may open the page and change something on it, in the company
//! that owns the record. `base/audit_views` asks again on every read, so the
//! address is checked as request input and picks no kind or permission.
use crate::{
    contributions::{PAGES, PORTAL_PAGES},
    APPROVE_ORDERS, CANCEL_ORDERS, CONFIGURE, MANAGE_ORDERS, MANAGE_REQUESTS, MANAGE_SUPPLIERS,
    VIEW, VIEW_REQUESTS,
};
use bilibi_authz::history::{HistoryOwner, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::{NamedOrganisation, ProofFuture, ReadClient, Scope};
use std::collections::BTreeMap;

/// How many records of one list the panel looks through, most recently changed
/// first. It lists 50 changes, so none of them is on a record left out.
const RECENT: i64 = 100;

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
    /// Without [`VIEW`], the reader opens only the requests they raised.
    own_requests: bool,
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
            if self.own_requests {
                match crate::requests::require_visible(&**client, scope, company, id).await {
                    Ok(()) => {}
                    Err(Error::NotFound | Error::Forbidden) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
            let mut sets = vec![TrailSet::new(self.kind, self.title, &[self.number]).of(id)];
            sets.extend(self.parts.iter().map(|part| {
                TrailSet::new(part.kind, part.title, part.name).holding(part.record, id)
            }));
            Ok(Trail::sets(sets).map(|trail| trail.hiding(self.hidden)))
        })
    }
}

/// One table a list page edits in place.
struct List {
    table: &'static str,
    kind: &'static str,
    title: &'static str,
    name: &'static [&'static str],
    edit: &'static [&'static str],
    part: Option<Part>,
}

/// The History of a page that edits lists in place.
struct Lists {
    lists: &'static [List],
    /// Whether the page lists the current company only.
    current_company: bool,
    hidden: &'static [&'static str],
}

impl HistoryOwner for Lists {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let client = db.get().await?;
            let mut sets = Vec::new();
            for list in self.lists {
                let mut companies = companies(&**client, scope, reader, VIEW, list.edit).await?;
                if self.current_company {
                    let current = scope.current_company().map(|company| company.get());
                    companies.retain(|company| Some(company.id.get()) == current);
                }
                if companies.is_empty() {
                    continue;
                }
                let ids: Vec<i64> = companies.iter().map(|company| company.id.get()).collect();
                let rows = client
                    .query(
                        &format!(
                            "SELECT id, company_id FROM {} WHERE tenant_id=$1 AND company_id=ANY($2) \
                             ORDER BY updated_at DESC, id DESC LIMIT $3",
                            list.table
                        ),
                        &[&scope.tenant(), &ids, &RECENT],
                    )
                    .await?;
                for row in rows {
                    let id: i64 = row.get(0);
                    let company: i64 = row.get(1);
                    // A reader of several companies is told which one changed.
                    let suffix = companies
                        .iter()
                        .find(|other| other.id.get() == company && companies.len() > 1)
                        .map(|company| format!(" · {}", company.name))
                        .unwrap_or_default();
                    let title = format!("{}{suffix}", list.title);
                    sets.push(TrailSet::new(list.kind, title, list.name).of(id));
                    if let Some(part) = &list.part {
                        sets.push(
                            TrailSet::new(part.kind, format!("{}{suffix}", part.title), part.name)
                                .holding(part.record, id),
                        );
                    }
                }
            }
            Ok(Trail::sets(sets).map(|trail| trail.hiding(self.hidden)))
        })
    }
}

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["order"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_purchasing_orders",
            view: VIEW,
            edit: &[
                MANAGE_ORDERS,
                APPROVE_ORDERS,
                CANCEL_ORDERS,
                MANAGE_SUPPLIERS
            ],
            kind: "supply_chain.purchasing.order",
            title: "Purchase order",
            number: "order_number",
            parts: &[
                Part {
                    kind: "supply_chain.purchasing.order_line",
                    title: "Line",
                    name: &["line_number", "description"],
                    record: "order_id",
                },
                Part {
                    kind: "supply_chain.purchasing.order_charge",
                    title: "Charge",
                    name: &["line_number", "description"],
                    record: "order_id",
                },
                Part {
                    kind: "supply_chain.purchasing.order_amendment",
                    title: "Amendment",
                    name: &["amendment_number"],
                    record: "order_id",
                },
            ],
            hidden: &[
                "approval_request_id",
                "purchase_request_id",
                "amendment_id",
                "superseded_by_amendment_id",
                "price_agreement_id",
                "created_by_user_id",
                "created_by_impersonator_id",
                "submitted_by_user_id",
                "approved_by_user_id",
            ],
            own_requests: false,
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["request"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_purchasing_requests",
            view: VIEW_REQUESTS,
            edit: &[MANAGE_REQUESTS, MANAGE_ORDERS],
            kind: "supply_chain.purchasing.request",
            title: "Purchase request",
            number: "request_number",
            parts: &[
                Part {
                    kind: "supply_chain.purchasing.request_line",
                    title: "Line",
                    name: &["line_number", "description"],
                    record: "request_id",
                },
                Part {
                    kind: "supply_chain.purchasing.request_attachment",
                    title: "Attachment",
                    name: &["name"],
                    record: "request_id",
                },
            ],
            hidden: &[
                "approval_request_id",
                "public_id",
                "created_by_user_id",
                "created_by_impersonator_id",
                "submitted_by_user_id",
                "decided_by_user_id",
            ],
            own_requests: true,
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["return"],
    Shows::Owner {
        owner: &Record {
            table: "supply_chain_purchasing_returns",
            view: VIEW,
            edit: &[MANAGE_ORDERS],
            kind: "supply_chain.purchasing.return",
            title: "Purchase return",
            number: "return_number",
            parts: &[Part {
                kind: "supply_chain.purchasing.return_line",
                title: "Line",
                name: &["description"],
                record: "return_id",
            }],
            hidden: &[
                "approval_request_id",
                "order_line_id",
                "created_by_user_id",
                "created_by_impersonator_id",
                "submitted_by_user_id",
                "posted_by_user_id",
            ],
            own_requests: false,
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["suppliers"],
    Shows::Owner {
        owner: &Lists {
            lists: &[
                List {
                    table: "supply_chain_purchasing_suppliers",
                    kind: "supply_chain.purchasing.supplier",
                    title: "Supplier",
                    name: &["code", "name"],
                    edit: &[MANAGE_SUPPLIERS],
                    part: None,
                },
                List {
                    table: "supply_chain_purchasing_tax_codes",
                    kind: "supply_chain.purchasing.tax_code",
                    title: "Tax code",
                    name: &["code", "name"],
                    edit: &[CONFIGURE],
                    part: None,
                },
            ],
            current_company: false,
            hidden: &["party_id", "party_kind"],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["prices"],
    Shows::Owner {
        owner: &Lists {
            lists: &[List {
                table: "supply_chain_purchasing_price_agreements",
                kind: "supply_chain.purchasing.price_agreement",
                title: "Price agreement",
                name: &["external_item_ref", "currency_code"],
                edit: &[CONFIGURE],
                part: None,
            }],
            current_company: false,
            hidden: &[],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["deliveries"],
    Shows::Owner {
        owner: &Lists {
            lists: &[
                List {
                    table: "supply_chain_purchasing_forwarders",
                    kind: "supply_chain.purchasing.forwarder",
                    title: "Forwarder",
                    name: &["code", "name"],
                    edit: &[CONFIGURE],
                    part: None,
                },
                List {
                    table: "supply_chain_purchasing_delivery_notices",
                    kind: "supply_chain.purchasing.delivery_notice",
                    title: "Delivery notice",
                    name: &["notice_number"],
                    edit: &[MANAGE_ORDERS, APPROVE_ORDERS],
                    part: Some(Part {
                        kind: "supply_chain.purchasing.delivery_notice_line",
                        title: "Delivery notice line",
                        name: &[],
                        record: "notice_id",
                    }),
                },
                List {
                    table: "supply_chain_purchasing_freight_bills",
                    kind: "supply_chain.purchasing.freight_bill",
                    title: "Freight bill",
                    name: &["bill_number"],
                    edit: &[APPROVE_ORDERS],
                    part: None,
                },
            ],
            current_company: true,
            hidden: &[
                "company_id",
                "documents",
                "order_line_id",
                "party_id",
                "party_kind",
                "submitted_at",
                "decided_at",
            ],
        },
        query: &[],
    }
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PAGES,
    ["requests", "orders", "returns"],
    Shows::None("Creates records here; each row opens a page with the History of that record.")
);

bilibi_authz::page_history!(
    "supply_chain/purchasing",
    PORTAL_PAGES,
    ["order", "notice", "bills"],
    Shows::None("A supplier or forwarder edits here; the Platform shows History to staff only.")
);
