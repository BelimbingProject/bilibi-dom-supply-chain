//! The Suppliers page's database-paged supplier and tax code lists, and order
//! line validation reading only the active tax codes its lines name.
use crate::{COMPANY, OTHER_COMPANY};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    ListBrowse, NewOrder, NewOrderLine, NewSupplier, NewTaxCode, Outcome, Purchasing, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::HashMap;

const SUPPLIERS: i64 = 26;
const TAX_CODES: i64 = 26;

fn check(holds: bool, label: &str) -> Result<()> {
    if holds {
        Ok(())
    } else {
        eprintln!("list browse proof: {label}");
        Err(Error::Internal)
    }
}

fn browse(search: &str, sort: &str, descending: bool, offset: i64, limit: i64) -> ListBrowse {
    ListBrowse {
        search: search.into(),
        sort: sort.into(),
        descending,
        offset,
        limit,
    }
}

async fn saved<T>(outcome: Outcome<T>) -> Result<T> {
    match outcome {
        Outcome::Saved(row) => Ok(row),
        _ => Err(Error::Internal),
    }
}

async fn page(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    query: &[(&str, &str)],
) -> Result<Box<dyn bilibi_ui::page::LiveState<Scope, Error>>> {
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let query: HashMap<String, String> = query
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let empty = HashMap::new();
    pages
        .0
        .mount(PageRequest {
            db,
            operation: "suppliers",
            scope: Some(manager),
            path: &empty,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::NotFound)
}

async fn send(
    db: &mut Db,
    live: &mut Box<dyn bilibi_ui::page::LiveState<Scope, Error>>,
    manager: &Scope,
    input: LiveInput<'_>,
) -> Result<String> {
    Ok(live
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "walkthrough",
            input,
        })
        .await?
        .html)
}

fn supplier_code(n: i64) -> String {
    format!("LIST-SUP-{n:03}")
}
fn tax_code(n: i64) -> String {
    format!("LIST-TAX-{n:03}")
}

pub(super) async fn run(db: &mut Db, services: &Services, manager: &Scope) -> Result<()> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    for n in 1..=SUPPLIERS {
        saved(
            purchasing
                .create_supplier(
                    db,
                    manager,
                    COMPANY,
                    &NewSupplier {
                        code: supplier_code(n),
                        name: format!("List Supplier {n:03}"),
                        ..NewSupplier::default()
                    },
                )
                .await?,
        )
        .await?;
    }
    let mut taxes = Vec::new();
    for n in 1..=TAX_CODES {
        taxes.push(
            saved(
                purchasing
                    .create_tax_code(
                        db,
                        manager,
                        COMPANY,
                        &NewTaxCode {
                            code: tax_code(n),
                            name: format!("List Tax {n:03}"),
                            rate: n.to_string(),
                            active: true,
                        },
                    )
                    .await?,
            )
            .await?,
        );
    }
    let inactive = saved(
        purchasing
            .create_tax_code(
                db,
                manager,
                COMPANY,
                &NewTaxCode {
                    code: "LIST-TAX-OFF".into(),
                    name: "List Tax Off".into(),
                    rate: "99".into(),
                    active: false,
                },
            )
            .await?,
    )
    .await?;

    let first = purchasing
        .browse_suppliers(
            db,
            manager,
            &[COMPANY],
            &browse("LIST-SUP-", "code", false, 0, 2),
        )
        .await?;
    check(
        first.total == SUPPLIERS
            && first.rows.len() == 2
            && first.rows[0].code == supplier_code(1)
            && first.rows[1].code == supplier_code(2),
        "supplier browse pages in the database",
    )?;
    let last = purchasing
        .browse_suppliers(
            db,
            manager,
            &[COMPANY],
            &browse("LIST-SUP-", "code", false, SUPPLIERS - 2, 2),
        )
        .await?;
    check(
        last.total == SUPPLIERS
            && last.rows.len() == 2
            && last.rows[0].code == supplier_code(SUPPLIERS - 1)
            && last.rows[1].code == supplier_code(SUPPLIERS),
        "supplier browse reads the last page",
    )?;
    let named = purchasing
        .browse_suppliers(
            db,
            manager,
            &[COMPANY],
            &browse("LIST-SUP-", "name", true, 0, 10),
        )
        .await?;
    check(
        named.total == SUPPLIERS && named.rows[0].code == supplier_code(SUPPLIERS),
        "supplier browse searches and sorts",
    )?;
    let elsewhere = purchasing
        .browse_suppliers(
            db,
            manager,
            &[OTHER_COMPANY],
            &browse("LIST-SUP-", "code", false, 0, 10),
        )
        .await?;
    check(
        elsewhere.total == 0,
        "supplier browse stays in the listed company",
    )?;
    check(
        purchasing
            .list_suppliers(db, manager, COMPANY, false)
            .await?
            .iter()
            .filter(|supplier| supplier.code.starts_with("LIST-SUP-"))
            .count() as i64
            == SUPPLIERS,
        "list_suppliers keeps every supplier",
    )?;

    let tax_first = purchasing
        .browse_tax_codes(
            db,
            manager,
            &[COMPANY],
            &browse("LIST-TAX-", "code", false, 0, 2),
        )
        .await?;
    check(
        tax_first.total == TAX_CODES + 1
            && tax_first.rows.len() == 2
            && tax_first.rows[0].code == tax_code(1),
        "tax code browse includes inactive codes and pages in the database",
    )?;
    let tax_rate = purchasing
        .browse_tax_codes(
            db,
            manager,
            &[COMPANY],
            &browse("LIST-TAX-", "rate", true, 0, 1),
        )
        .await?;
    check(
        tax_rate.total == TAX_CODES + 1 && tax_rate.rows[0].code == "LIST-TAX-OFF",
        "tax code browse sorts by rate",
    )?;
    check(
        purchasing
            .list_tax_codes(db, manager, COMPANY, false)
            .await?
            .iter()
            .filter(|tax| tax.code.starts_with("LIST-TAX-"))
            .count() as i64
            == TAX_CODES + 1,
        "list_tax_codes keeps every tax code",
    )?;
    check(
        purchasing
            .get_tax_code(db, manager, COMPANY, taxes[2].id)
            .await?
            .is_some_and(|tax| tax.code == tax_code(3))
            && purchasing
                .get_tax_code(db, manager, OTHER_COMPANY, taxes[2].id)
                .await?
                .is_none(),
        "get_tax_code reads one code in its own company only",
    )?;

    let mut live = page(
        db,
        services,
        manager,
        &[("company", "1"), ("search", "LIST-SUP-")],
    )
    .await?;
    let first_page = send(db, &mut live, manager, LiveInput::Refresh).await?;
    check(
        first_page.contains(&supplier_code(1))
            && first_page.contains(&supplier_code(25))
            && !first_page.contains(&supplier_code(26))
            && first_page.contains("Showing 1 to 25 of 26 results"),
        "the Suppliers page shows one database page",
    )?;
    let second_page = send(
        db,
        &mut live,
        manager,
        LiveInput::Event(&json!({"type": "suppliers_page", "page": "2"})),
    )
    .await?;
    check(
        second_page.contains(&supplier_code(26))
            && !second_page.contains(&supplier_code(1))
            && second_page.contains("Showing 26 to 26 of 26 results"),
        "the Suppliers page pager reads the next database page",
    )?;
    let reversed = send(
        db,
        &mut live,
        manager,
        LiveInput::Event(&json!({"type": "suppliers_grid", "op": "sort", "sort": "name"})),
    )
    .await?;
    check(
        reversed.contains(&supplier_code(1))
            && !reversed.contains(&supplier_code(26))
            && reversed.contains("Showing 1 to 25 of 26 results"),
        "the Suppliers page sort returns to page one",
    )?;
    let resized = send(
        db,
        &mut live,
        manager,
        LiveInput::Event(&json!({"type": "suppliers_filters", "filters[perPage]": "50"})),
    )
    .await?;
    check(
        resized.contains(&supplier_code(1))
            && resized.contains(&supplier_code(26))
            && resized.contains("Showing 1 to 26 of 26 results"),
        "the Suppliers page page-size form reads the whole page",
    )?;

    let mut tax_live = page(
        db,
        services,
        manager,
        &[
            ("company", "1"),
            ("tax_search", "LIST-TAX-"),
            ("tax_per_page", "25"),
        ],
    )
    .await?;
    let tax_html = send(db, &mut tax_live, manager, LiveInput::Refresh).await?;
    check(
        tax_html.contains(&tax_code(1))
            && tax_html.contains(&tax_code(25))
            && !tax_html.contains(&tax_code(26))
            && !tax_html.contains("LIST-TAX-OFF")
            && tax_html.contains("Showing 1 to 25 of 27 results"),
        "the tax code table pages separately in the database",
    )?;
    let tax_second = send(
        db,
        &mut tax_live,
        manager,
        LiveInput::Event(&json!({"type": "tax_codes_page", "page": "2"})),
    )
    .await?;
    check(
        tax_second.contains(&tax_code(26))
            && tax_second.contains("LIST-TAX-OFF")
            && !tax_second.contains(&tax_code(1)),
        "the tax code pager reads its own next page",
    )?;

    let supplier = purchasing
        .list_suppliers(db, manager, COMPANY, true)
        .await?
        .into_iter()
        .find(|supplier| supplier.code == supplier_code(1))
        .ok_or(Error::NotFound)?;
    let order = saved(
        purchasing
            .create_order(
                db,
                manager,
                COMPANY,
                &NewOrder {
                    supplier_id: Some(supplier.id),
                    currency_code: "MYR".into(),
                    lines: vec![NewOrderLine {
                        description: "List tax line".into(),
                        quantity: "2".into(),
                        unit: "each".into(),
                        unit_price: "5.00".into(),
                        tax_code_id: Some(taxes[1].id),
                        ..NewOrderLine::default()
                    }],
                    ..NewOrder::default()
                },
            )
            .await?,
    )
    .await?;
    check(
        order.lines[0].tax_rate == Some("2".parse::<Decimal>().unwrap_or_default()),
        "order line validation snapshots the rate of the tax code it names",
    )?;
    check(
        matches!(
            purchasing
                .create_order(
                    db,
                    manager,
                    COMPANY,
                    &NewOrder {
                        supplier_id: Some(supplier.id),
                        currency_code: "MYR".into(),
                        lines: vec![NewOrderLine {
                            description: "Inactive tax line".into(),
                            quantity: "1".into(),
                            unit: "each".into(),
                            unit_price: "5.00".into(),
                            tax_code_id: Some(inactive.id),
                            ..NewOrderLine::default()
                        }],
                        ..NewOrder::default()
                    },
                )
                .await?,
            Outcome::Refused(_)
        ),
        "an active tax code is still required",
    )?;
    println!(
        "list browse proof: supplier and tax code lists page, search and sort in the database, \
         picker lists keep every row, and order lines read only their named tax code"
    );
    Ok(())
}
