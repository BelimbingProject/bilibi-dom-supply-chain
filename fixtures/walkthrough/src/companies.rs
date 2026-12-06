//! No current company: purchase orders and goods receipts follow the companies
//! a role allows, and a missing company is never company 0.
use bilibi_database::{Error, Result};
use bilibi_supply_chain_purchasing::{NewOrder, NewOrderLine, OrderQuery, Outcome};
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
    let home = supplier(&purchasing, db, &open, COMPANY, "KEDAI-BESI").await?;
    let other = supplier(&purchasing, db, &open, OTHER_COMPANY, "ELSEWHERE").await?;
    let home_order = saved(
        "draft in the first company",
        purchasing
            .create_order(db, &open, COMPANY, &draft(home, "Proof tape"))
            .await?,
    )?;
    let other_order = saved(
        "draft in the second company",
        purchasing
            .create_order(db, &open, OTHER_COMPANY, &draft(other, "Proof box"))
            .await?,
    )?;
    let both = purchasing
        .list_orders_in(
            db,
            &open,
            &[COMPANY, OTHER_COMPANY],
            OrderQuery {
                limit: 100,
                ..OrderQuery::default()
            },
        )
        .await?;
    let ids: Vec<i64> = both.iter().map(|order| order.id).collect();
    if !ids.contains(&home_order) || !ids.contains(&other_order) {
        eprintln!("no-company proof: the cross-company list missed a new order");
        return Err(Error::Internal);
    }
    let only_home = purchasing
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
    if only_home.iter().any(|order| order.company_id != COMPANY) {
        eprintln!("no-company proof: the company filter included another company");
        return Err(Error::Internal);
    }
    let opened = purchasing
        .get_order_in_tenant(db, &open, other_order)
        .await?;
    if opened.as_ref().map(|order| order.company_id) != Some(OTHER_COMPANY) {
        eprintln!("no-company proof: opening an order used the missing current company");
        return Err(Error::Internal);
    }
    expect_not_found(
        "company 0",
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
    expect_not_found(
        "unknown company",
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
    let deleted: i64 = {
        let client = db.get().await?;
        client
            .query_one(
                "INSERT INTO companies (tenant_id, name, code, status, deleted_at) \
                 VALUES ($1, 'Deleted proof company', 'deleted-proof', 'active', now()) RETURNING id",
                &[&TENANT],
            )
            .await?
            .get(0)
    };
    expect_not_found(
        "soft-deleted company",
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
    let viewer = {
        let client = db.get().await?;
        authentication
            .authenticate_job(&**client, TENANT, VIEWER, None)
            .await?
    };
    expect_not_found(
        "viewer",
        purchasing
            .list_orders_in(
                db,
                &viewer,
                &[COMPANY, OTHER_COMPANY],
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
            &[COMPANY, OTHER_COMPANY],
            ReceiptQuery {
                limit: 100,
                ..ReceiptQuery::default()
            },
        )
        .await?;
    if receipts.is_empty()
        || receipts
            .iter()
            .any(|receipt| receipt.company_id != COMPANY && receipt.company_id != OTHER_COMPANY)
    {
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
    println!("no current company: listed, filtered, opened, and refused the wrong companies");
    Ok(())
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

fn expect_not_found<T>(step: &str, result: Result<T>) -> Result<()> {
    match result {
        Err(Error::NotFound) => Ok(()),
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
