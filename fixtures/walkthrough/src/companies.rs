//! No current company: reach follows the role, not a desk. The manager's
//! tenant-wide role reaches every operating company of the tenant, so another
//! operating company is a work target without a desk. A trading partner is
//! refused, another tenant's company and a soft-deleted one are not found, and
//! a missing company is never company 0.
use bilibi_database::{Error, Result};
use bilibi_supply_chain_purchasing::{NewOrder, NewOrderLine, OrderQuery, Outcome, VIEW};
use bilibi_supply_chain_receiving::ReceiptQuery;

use crate::{COMPANY, MANAGER, OTHER_COMPANY, TENANT, VIEWER};

pub async fn run(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
) -> Result<()> {
    let purchasing = services.get::<bilibi_supply_chain_purchasing::Purchasing>(
        bilibi_supply_chain_purchasing::SERVICE,
    )?;
    let receiving = services
        .get::<bilibi_supply_chain_receiving::Receiving>(bilibi_supply_chain_receiving::SERVICE)?;
    let authentication =
        services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
    let open = {
        let client = db.get().await?;
        authentication
            .authenticate_job(&**client, TENANT, MANAGER, None)
            .await?
    };
    if open.current_company().is_some() {
        eprintln!("no-company proof: the manager still had a current company");
        return Err(Error::Internal);
    }
    let party = vendor_party(db).await?;
    let held = {
        let client = db.get().await?;
        purchasing.companies_holding(&**client, &open, VIEW).await?
    };
    let held_ids: Vec<i64> = held.iter().map(|company| company.id.get()).collect();
    if !held_ids.contains(&COMPANY)
        || !held_ids.contains(&OTHER_COMPANY)
        || held_ids.contains(&party)
    {
        eprintln!("no-company proof: companies_holding was {held_ids:?}, vendor {party}");
        return Err(Error::Internal);
    }
    let home = supplier(&purchasing, db, &open, COMPANY, "KEDAI-BESI").await?;
    let home_order = saved(
        "draft at the manager's desk",
        purchasing
            .create_order(db, &open, COMPANY, &draft(home, "Proof tape"))
            .await?,
    )?;
    let listed = purchasing
        .list_orders_in(
            db,
            &open,
            &[COMPANY],
            OrderQuery {
                limit: 100,
                ..OrderQuery::default()
            },
        )
        .await?;
    if !listed.iter().any(|order| order.id == home_order)
        || listed.iter().any(|order| order.company_id != COMPANY)
    {
        eprintln!("no-company proof: the desk's orders were missing or from another company");
        return Err(Error::Internal);
    }
    let opened = purchasing
        .get_order_in_tenant(db, &open, home_order)
        .await?;
    if opened.as_ref().map(|order| order.company_id) != Some(COMPANY) {
        eprintln!("no-company proof: opening an order used the missing current company");
        return Err(Error::Internal);
    }
    let elsewhere = purchasing
        .list_orders_in(
            db,
            &open,
            &[OTHER_COMPANY],
            OrderQuery {
                limit: 100,
                ..OrderQuery::default()
            },
        )
        .await?;
    if elsewhere
        .iter()
        .any(|order| order.company_id != OTHER_COMPANY)
    {
        eprintln!("no-company proof: the other company's orders came from another company");
        return Err(Error::Internal);
    }
    let nothing = purchasing
        .list_orders_in(db, &open, &[], OrderQuery::default())
        .await?;
    if !nothing.is_empty() {
        eprintln!("no-company proof: an empty company list returned rows");
        return Err(Error::Internal);
    }
    expect(
        "company 0",
        Error::NotFound,
        purchasing
            .list_orders_in(
                db,
                &open,
                &[0],
                OrderQuery {
                    limit: 10,
                    ..OrderQuery::default()
                },
            )
            .await,
    )?;
    expect(
        "unknown company",
        Error::NotFound,
        purchasing
            .list_orders_in(
                db,
                &open,
                &[i64::MAX],
                OrderQuery {
                    limit: 10,
                    ..OrderQuery::default()
                },
            )
            .await,
    )?;
    let deleted =
        insert_company(db, TENANT, "Deleted proof company", "deleted-proof", true).await?;
    expect(
        "soft-deleted company",
        Error::NotFound,
        purchasing
            .list_orders_in(
                db,
                &open,
                &[deleted],
                OrderQuery {
                    limit: 10,
                    ..OrderQuery::default()
                },
            )
            .await,
    )?;
    let elsewhere =
        insert_company(db, 2, "Other tenant company", "other-tenant-proof", false).await?;
    expect(
        "other tenant",
        Error::NotFound,
        purchasing
            .list_orders_in(
                db,
                &open,
                &[elsewhere],
                OrderQuery {
                    limit: 10,
                    ..OrderQuery::default()
                },
            )
            .await,
    )?;
    expect(
        "trading partner",
        Error::Forbidden,
        purchasing
            .list_orders_in(
                db,
                &open,
                &[party],
                OrderQuery {
                    limit: 10,
                    ..OrderQuery::default()
                },
            )
            .await,
    )?;
    let viewer = {
        let client = db.get().await?;
        authentication
            .authenticate_job(&**client, TENANT, VIEWER, None)
            .await?
    };
    expect(
        "viewer",
        Error::Forbidden,
        purchasing
            .list_orders_in(
                db,
                &viewer,
                &[COMPANY],
                OrderQuery {
                    limit: 10,
                    ..OrderQuery::default()
                },
            )
            .await,
    )?;
    let receipts = receiving
        .list_receipts_in(
            db,
            &open,
            &[COMPANY],
            ReceiptQuery {
                limit: 100,
                ..ReceiptQuery::default()
            },
        )
        .await?;
    if receipts.is_empty() || receipts.iter().any(|receipt| receipt.company_id != COMPANY) {
        eprintln!("no-company proof: goods receipts were missing or from another company");
        return Err(Error::Internal);
    }
    let receipt = receiving
        .get_receipt_in_tenant(db, &open, receipts[0].id)
        .await?;
    if receipt.is_none() {
        eprintln!("no-company proof: opening a goods receipt failed");
        return Err(Error::Internal);
    }
    expect(
        "receipt at a company the role reaches",
        Error::Forbidden,
        receiving
            .list_receipts_in(
                db,
                &viewer,
                &[COMPANY],
                ReceiptQuery {
                    limit: 10,
                    ..ReceiptQuery::default()
                },
            )
            .await,
    )?;
    let other_receipts = receiving
        .list_receipts_in(
            db,
            &open,
            &[OTHER_COMPANY],
            ReceiptQuery {
                limit: 10,
                ..ReceiptQuery::default()
            },
        )
        .await?;
    if other_receipts
        .iter()
        .any(|receipt| receipt.company_id != OTHER_COMPANY)
    {
        eprintln!("no-company proof: the other company's receipts came from another company");
        return Err(Error::Internal);
    }
    println!("no current company: reached both operating companies, and refused the party");
    Ok(())
}

async fn vendor_party(db: &mut bilibi_database::Db) -> Result<i64> {
    let client = db.get().await?;
    let party: Option<i64> = client
        .query_one(
            "SELECT party_id FROM supply_chain_purchasing_suppliers \
             WHERE company_id = $1 AND code = 'KEDAI-BESI'",
            &[&COMPANY],
        )
        .await?
        .get(0);
    party.ok_or_else(|| {
        eprintln!("no-company proof: KEDAI-BESI has no vendor organisation");
        Error::Internal
    })
}

async fn insert_company(
    db: &mut bilibi_database::Db,
    tenant: i64,
    name: &str,
    code: &str,
    deleted: bool,
) -> Result<i64> {
    let client = db.get().await?;
    let deleted_at: Option<std::time::SystemTime> = deleted.then(std::time::SystemTime::now);
    Ok(client
        .query_one(
            "INSERT INTO companies (tenant_id, name, code, status, deleted_at) \
             VALUES ($1, $2, $3, 'active', $4) RETURNING id",
            &[&tenant, &name, &code, &deleted_at],
        )
        .await?
        .get(0))
}

async fn supplier(
    purchasing: &bilibi_supply_chain_purchasing::Purchasing,
    db: &bilibi_database::Db,
    scope: &bilibi_tenancy::Scope,
    company: i64,
    code: &str,
) -> Result<i64> {
    let found = purchasing.list_suppliers(db, scope, company, true).await?;
    found
        .iter()
        .find(|supplier| supplier.code == code)
        .map(|supplier| supplier.id)
        .ok_or_else(|| {
            eprintln!("no-company proof: supplier {code} is missing");
            Error::Internal
        })
}

fn draft(supplier: i64, description: &str) -> NewOrder {
    NewOrder {
        supplier_id: Some(supplier),
        currency_code: "MYR".into(),
        lines: vec![NewOrderLine {
            description: description.into(),
            quantity: "1".into(),
            unit: "roll".into(),
            unit_price: "1.00".into(),
            ..NewOrderLine::default()
        }],
        ..NewOrder::default()
    }
}

fn saved(step: &str, outcome: Outcome<bilibi_supply_chain_purchasing::Order>) -> Result<i64> {
    match outcome {
        Outcome::Saved(order) => Ok(order.id),
        Outcome::Refused(refusal) => {
            eprintln!("no-company proof: {step} refused ({})", refusal.text());
            Err(Error::Internal)
        }
        Outcome::CompanyArchived => {
            eprintln!("no-company proof: {step} refused (company archived)");
            Err(Error::Internal)
        }
    }
}

fn expect<T>(step: &str, expected: Error, result: Result<T>) -> Result<()> {
    match result {
        Err(error) if same(&error, &expected) => Ok(()),
        Ok(_) => {
            eprintln!("no-company proof: {step} was allowed");
            Err(Error::Internal)
        }
        Err(error) => {
            eprintln!("no-company proof: {step} returned {error}");
            Err(error)
        }
    }
}

fn same(error: &Error, expected: &Error) -> bool {
    matches!(
        (error, expected),
        (Error::NotFound, Error::NotFound) | (Error::Forbidden, Error::Forbidden)
    )
}
