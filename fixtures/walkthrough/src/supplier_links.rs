//! Linking a supplier to a Core company that already exists: the second buying
//! company shares the vendor instead of minting a duplicate Core company, a
//! second call returns the same supplier, a denied capability, an archived
//! buying company, an archived vendor with an existing relationship and
//! non-positive party IDs are refused, and `create_supplier` still creates its
//! own company.
use crate::{order_line, COMPANY, OTHER_COMPANY, TENANT};
use bilibi_database::{Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    FieldError, NewOrder, NewSupplier, Outcome, Purchasing, Refusal, Supplier, SupplierChanges,
    SERVICE,
};
use bilibi_tenancy::Scope;

fn check(holds: bool, label: &str) -> Result<()> {
    if holds {
        Ok(())
    } else {
        eprintln!("supplier link proof: {label}");
        Err(Error::Internal)
    }
}

fn supplier(code: &str, name: &str) -> NewSupplier {
    NewSupplier {
        code: code.into(),
        name: name.into(),
        ..NewSupplier::default()
    }
}

fn saved(outcome: Outcome<Supplier>) -> Result<Supplier> {
    match outcome {
        Outcome::Saved(supplier) => Ok(supplier),
        Outcome::Refused(refusal) => {
            eprintln!("supplier link proof: refused ({})", refusal.text());
            Err(Error::Internal)
        }
        Outcome::CompanyArchived => {
            eprintln!("supplier link proof: refused (company archived)");
            Err(Error::Internal)
        }
    }
}

async fn company_count(client: &tokio_postgres::Client) -> Result<i64> {
    Ok(client
        .query_one(
            "SELECT count(*) FROM companies WHERE tenant_id=$1",
            &[&TENANT],
        )
        .await?
        .get(0))
}

pub async fn run(
    db: &mut bilibi_database::Db,
    services: &Services,
    manager: &Scope,
    admin: &Scope,
    viewer: &Scope,
    client: &tokio_postgres::Client,
) -> Result<()> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let kedai = purchasing
        .list_suppliers(db, manager, COMPANY, false)
        .await?
        .into_iter()
        .find(|supplier| supplier.code == "KEDAI-BESI")
        .ok_or(Error::NotFound)?;
    let party = kedai.party_id.ok_or(Error::Internal)?;
    check(
        kedai.party_kind.as_deref() == Some("company"),
        "KEDAI-BESI is bound to a Core company",
    )?;

    // The same vendor, sold to by a second buying company: its own supplier
    // row and its own vendor relationship, no second Core company. The code is
    // the one company 1 already uses, which a tenant-wide Core company code
    // would have made impossible.
    let before = company_count(client).await?;
    let linked = saved(
        purchasing
            .create_supplier_for_party(
                db,
                manager,
                OTHER_COMPANY,
                party,
                &supplier("KEDAI-BESI", "Kedai Besi (second buying company)"),
            )
            .await?,
    )?;
    let after = company_count(client).await?;
    check(before == after, "linking mints no Core company")?;
    check(
        linked.company_id == OTHER_COMPANY
            && linked.party_kind.as_deref() == Some("company")
            && linked.party_id == Some(party),
        "the second company's row is bound to the same Core company",
    )?;

    // Running it again finds the row by its party and changes nothing.
    let audit_before: (i64, i64) = {
        let row = client
            .query_one(
                "SELECT (SELECT count(*) FROM base_audit_mutations), \
                        (SELECT count(*) FROM base_audit_actions)",
                &[],
            )
            .await?;
        (row.get(0), row.get(1))
    };
    let again = saved(
        purchasing
            .create_supplier_for_party(
                db,
                manager,
                OTHER_COMPANY,
                party,
                &supplier("KEDAI-BESI", "Kedai Besi (second buying company)"),
            )
            .await?,
    )?;
    let audit_after: (i64, i64) = {
        let row = client
            .query_one(
                "SELECT (SELECT count(*) FROM base_audit_mutations), \
                        (SELECT count(*) FROM base_audit_actions)",
                &[],
            )
            .await?;
        (row.get(0), row.get(1))
    };
    check(
        again.id == linked.id
            && company_count(client).await? == after
            && audit_before == audit_after,
        "a second call returns the same supplier and records no change",
    )?;
    let rows: i64 = client
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_suppliers \
             WHERE tenant_id=$1 AND party_kind='company' AND party_id=$2 AND company_id IN ($3,$4)",
            &[&TENANT, &party, &COMPANY, &OTHER_COMPANY],
        )
        .await?
        .get(0);
    let sources: i64 = client
        .query_one(
            "SELECT count(DISTINCT r.source_organisation_id) FROM company_relationships r \
             JOIN company_relationship_roles role \
               ON role.tenant_id=r.tenant_id AND role.id=r.role_id AND role.code='vendor' \
             WHERE r.tenant_id=$1 AND r.target_organisation_id=$2 AND r.unlinked_at IS NULL \
               AND r.source_organisation_id IN ($3,$4)",
            &[&TENANT, &party, &COMPANY, &OTHER_COMPANY],
        )
        .await?
        .get(0);
    check(
        rows == 2 && sources == 2,
        "two buying companies keep one supplier each for the same Core company",
    )?;
    let registered: i64 = client
        .query_one(
            "SELECT count(*) FROM base_events \
             WHERE tenant_id=$1 AND publisher='supply_chain/purchasing' \
               AND name='supply_chain/purchasing.supplier_registered' \
               AND (payload->>'supplier_id')::bigint=$2",
            &[&TENANT, &linked.id],
        )
        .await?
        .get(0);
    check(
        registered == 1,
        "the linked supplier records one registration event",
    )?;

    // A caller without the capability changes nothing.
    match purchasing
        .create_supplier_for_party(
            db,
            viewer,
            COMPANY,
            party,
            &supplier("VIEWER-LINK", "Viewer link"),
        )
        .await
    {
        Err(Error::Forbidden) => println!("viewer links a supplier: refused (forbidden)"),
        other => {
            eprintln!("viewer links a supplier: {other:?}");
            return Err(Error::Internal);
        }
    }

    // Receiving archived this company after assigning the administrator a desk.
    match purchasing
        .create_supplier_for_party(
            db,
            admin,
            crate::ARCHIVED,
            party,
            &supplier("ARCHIVED-LINK", "Archived link"),
        )
        .await?
    {
        Outcome::CompanyArchived => {
            println!(
                "administrator links a supplier in an archived company: refused (company archived)"
            )
        }
        other => {
            eprintln!("administrator links a supplier in an archived company: {other:?}");
            return Err(Error::Internal);
        }
    }

    // An archived vendor that already has a vendor relationship is still not a
    // company to link: the relationship does not stand in for Core's proof.
    let retired: i64 = client
        .query_one(
            "INSERT INTO companies (tenant_id,name,code,status) \
             VALUES ($1,'Archived vendor','archived-vendor-proof','archived') RETURNING id",
            &[&TENANT],
        )
        .await?
        .get(0);
    client
        .execute(
            "INSERT INTO company_relationships \
               (tenant_id,source_organisation_id,target_organisation_id,role_id) \
             SELECT $1,$2,$3,id FROM company_relationship_roles WHERE tenant_id=$1 AND code='vendor'",
            &[&TENANT, &COMPANY, &retired],
        )
        .await?;
    match purchasing
        .create_supplier_for_party(
            db,
            manager,
            COMPANY,
            retired,
            &supplier("RETIRED-VENDOR", "Archived vendor"),
        )
        .await?
    {
        Outcome::Refused(_) => {
            println!("manager links an archived vendor with an existing relationship: refused")
        }
        other => {
            eprintln!("manager links an archived vendor: {other:?}");
            return Err(Error::Internal);
        }
    }
    let leaked: i64 = client
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_suppliers \
             WHERE tenant_id=$1 AND party_kind='company' AND party_id=$2",
            &[&TENANT, &retired],
        )
        .await?
        .get(0);
    check(leaked == 0, "no supplier is bound to the archived vendor")?;

    for missing in [0, -1] {
        match purchasing
            .create_supplier_for_party(
                db,
                manager,
                COMPANY,
                missing,
                &supplier("BAD-PARTY", "Bad party"),
            )
            .await?
        {
            Outcome::Refused(Refusal::Invalid(errors))
                if errors == [FieldError::new("party_id", "does not exist")] => {}
            other => {
                eprintln!("manager links non-positive party {missing}: {other:?}");
                return Err(Error::Internal);
            }
        }
    }

    // Creating a supplier still mints its Core company.
    let before = company_count(client).await?;
    let minted = saved(
        purchasing
            .create_supplier(db, manager, COMPANY, &supplier("MINTED-CO", "Minted Co."))
            .await?,
    )?;
    check(
        company_count(client).await? == before + 1,
        "create_supplier still creates its Core company",
    )?;
    check(
        minted.party_id.is_some_and(|id| id != party),
        "the minted supplier is a different Core company",
    )?;
    link_unlinked(db, &purchasing, manager, viewer, client, party).await?;
    println!(
        "supplier link proof: existing Core company linked, second call idempotent, \
         two buying companies share it, capability and archived company refused, \
         create_supplier unchanged"
    );
    Ok(())
}

/// A supplier from before Core links: the edit links it once, to a vendor of
/// its company, taking it from a duplicate nothing names, and its open order
/// learns the party.
async fn link_unlinked(
    db: &mut bilibi_database::Db,
    purchasing: &Purchasing,
    manager: &Scope,
    viewer: &Scope,
    client: &tokio_postgres::Client,
    used_party: i64,
) -> Result<()> {
    let legacy = saved(
        purchasing
            .create_supplier(db, manager, COMPANY, &supplier("LEGACY-CO", "Legacy Co."))
            .await?,
    )?;
    let vendor = legacy.party_id.ok_or(Error::Internal)?;
    client
        .execute(
            "UPDATE supply_chain_purchasing_suppliers SET party_kind=NULL,party_id=NULL WHERE id=$1",
            &[&legacy.id],
        )
        .await?;
    let duplicate = saved(
        purchasing
            .create_supplier_for_party(
                db,
                manager,
                COMPANY,
                vendor,
                &supplier("LEGACY-DUP", "Legacy Co. again"),
            )
            .await?,
    )?;
    let order = match purchasing
        .create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                supplier_id: Some(legacy.id),
                currency_code: "MYR".into(),
                lines: vec![order_line("Legacy item", "3", "box", "2.5", None)],
                ..NewOrder::default()
            },
        )
        .await?
    {
        Outcome::Saved(order) => order,
        _ => return Err(Error::Internal),
    };
    check(
        matches!(
            purchasing
                .submit_order(db, manager, COMPANY, order.id)
                .await?,
            Outcome::Saved(_)
        ),
        "the unlinked supplier's order is submitted",
    )?;
    let link = |id| SupplierChanges {
        party: Some(("company".into(), id)),
        ..SupplierChanges::default()
    };
    check(
        matches!(
            purchasing
                .update_supplier(db, viewer, COMPANY, legacy.id, &link(vendor))
                .await,
            Err(Error::Forbidden)
        ),
        "a viewer cannot link a supplier",
    )?;
    check(
        matches!(
            purchasing
                .update_supplier(db, manager, COMPANY, legacy.id, &link(used_party))
                .await?,
            Outcome::Refused(_)
        ),
        "a vendor on a supplier with orders is refused",
    )?;
    refuse_landed_cost_holder(db, purchasing, manager, client, legacy.id).await?;
    let linked = saved(
        purchasing
            .update_supplier(db, manager, COMPANY, legacy.id, &link(vendor))
            .await?,
    )?;
    check(
        linked.id == legacy.id && linked.party_id == Some(vendor),
        "linking keeps the supplier and sets its party",
    )?;
    let released = purchasing
        .get_supplier(db, manager, COMPANY, duplicate.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        !released.active && released.party_id.is_none(),
        "the unused duplicate gives up the vendor and is deactivated",
    )?;
    let status = |supplier: i64| async move {
        client
            .query(
                "SELECT name, payload->'party_id' FROM base_events \
                 WHERE tenant_id=$1 AND publisher='supply_chain/purchasing' AND subject=$2 \
                   AND name IN ('supply_chain/purchasing.supplier_deactivated',\
                                'supply_chain/purchasing.supplier_reactivated')",
                &[&TENANT, &format!("supplier:{supplier}")],
            )
            .await
    };
    let released_events = status(duplicate.id).await?;
    check(
        released_events.len() == 1
            && released_events[0].get::<_, String>(0)
                == "supply_chain/purchasing.supplier_deactivated"
            && released_events[0].get::<_, serde_json::Value>(1).is_null()
            && status(legacy.id).await?.is_empty(),
        "the released duplicate records one deactivation without a party, the linked supplier none",
    )?;
    check(
        matches!(
            purchasing
                .update_supplier(db, manager, COMPANY, legacy.id, &link(vendor))
                .await?,
            Outcome::Refused(_)
        ),
        "a linked supplier is not linked again",
    )?;
    // The released duplicate has a registration event already; a later link to
    // another vendor records its own.
    let other: i64 = client
        .query_one(
            "INSERT INTO companies (tenant_id,name,code,status) \
             VALUES ($1,'Free vendor','free-vendor-proof','active') RETURNING id",
            &[&TENANT],
        )
        .await?
        .get(0);
    client
        .execute(
            "INSERT INTO company_relationships \
               (tenant_id,source_organisation_id,target_organisation_id,role_id) \
             SELECT $1,$2,$3,id FROM company_relationship_roles WHERE tenant_id=$1 AND code='vendor'",
            &[&TENANT, &COMPANY, &other],
        )
        .await?;
    let relinked = saved(
        purchasing
            .update_supplier(db, manager, COMPANY, duplicate.id, &link(other))
            .await?,
    )?;
    check(
        relinked.party_id == Some(other),
        "the released duplicate is linked to another vendor",
    )?;
    let recorded = || async {
        let rows = client
            .query(
                "SELECT split_part(name, '.', 2) FROM base_events \
                 WHERE tenant_id=$1 AND publisher='supply_chain/purchasing' AND subject=$2 \
                 ORDER BY id",
                &[&TENANT, &format!("supplier:{}", duplicate.id)],
            )
            .await?;
        Ok::<Vec<String>, Error>(rows.iter().map(|row| row.get(0)).collect())
    };
    let mut wanted = vec![
        "supplier_registered",
        "supplier_deactivated",
        "supplier_registered",
        "supplier_deactivated",
    ];
    check(
        recorded().await? == wanted,
        "linking an inactive supplier records its registration, then a deactivation",
    )?;
    for (active, status) in [
        (true, "supplier_reactivated"),
        (false, "supplier_deactivated"),
    ] {
        client
            .execute(
                "UPDATE supply_chain_purchasing_suppliers SET party_kind=NULL,party_id=NULL WHERE id=$1",
                &[&duplicate.id],
            )
            .await?;
        saved(
            purchasing
                .update_supplier(
                    db,
                    manager,
                    COMPANY,
                    duplicate.id,
                    &SupplierChanges {
                        active: Some(active),
                        ..link(other)
                    },
                )
                .await?,
        )?;
        wanted.extend(["supplier_registered", status]);
        check(
            recorded().await? == wanted,
            "a link that changes active records its registration, then the status",
        )?;
    }
    let sent: i64 = client
        .query_one(
            "SELECT count(*) FROM base_events WHERE name='supply_chain/purchasing.supplier_registered' \
             AND subject=$1 AND (payload->>'party_id')::bigint=$2 AND (payload->>'supplier_id')::bigint=$3",
            &[&format!("order:{}", order.id), &vendor, &legacy.id],
        )
        .await?
        .get(0);
    check(
        sent == 1,
        "the open order is sent its supplier's party once",
    )?;
    let kept = purchasing
        .get_order(db, manager, COMPANY, order.id)
        .await?
        .ok_or(Error::NotFound)?;
    check(
        kept.supplier_id == legacy.id && kept.lines[0].quantity == order.lines[0].quantity,
        "linking leaves the order unchanged",
    )
}

/// A duplicate named only by a Receiving landed cost keeps its vendor.
async fn refuse_landed_cost_holder(
    db: &mut bilibi_database::Db,
    purchasing: &Purchasing,
    manager: &Scope,
    client: &tokio_postgres::Client,
    legacy: i64,
) -> Result<()> {
    let holder = saved(
        purchasing
            .create_supplier(db, manager, COMPANY, &supplier("CARRIER-CO", "Carrier Co."))
            .await?,
    )?;
    let vendor = holder.party_id.ok_or(Error::Internal)?;
    client
        .execute(
            "WITH cost AS (\
               INSERT INTO supply_chain_receiving_landed_costs\
               (tenant_id,company_id,landed_cost_number,effective_on,currency_code,supplier_id,\
                created_by_user_id,inserted_at,updated_at) \
               VALUES($1,$2,999999,current_date,'MYR',$3,1,now(),now()) RETURNING id) \
             INSERT INTO supply_chain_receiving_landed_cost_events\
             (tenant_id,company_id,landed_cost_id,to_status,actor_user_id,occurred_at) \
             SELECT $1,$2,id,'draft',1,now() FROM cost",
            &[&TENANT, &COMPANY, &holder.id],
        )
        .await?;
    check(
        matches!(
            purchasing
                .update_supplier(
                    db,
                    manager,
                    COMPANY,
                    legacy,
                    &SupplierChanges {
                        party: Some(("company".into(), vendor)),
                        ..SupplierChanges::default()
                    },
                )
                .await?,
            Outcome::Refused(_)
        ),
        "a vendor on a supplier with a landed cost is refused",
    )
}
