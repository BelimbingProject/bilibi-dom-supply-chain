//! Supplier status events: each flip of `active` records one
//! `supplier_deactivated` or `supplier_reactivated` event with a key of its
//! own, from the Suppliers page and from a reviewed plan alike; a preview and a
//! save that leaves `active` alone record none; and a supplier created
//! inactive records its registration and then one deactivation. The
//! stale page proof (`stale_pages.rs`) then runs on that supplier.
use crate::parity::Agent;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlannedOperation, Plans},
};
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{NewSupplier, Outcome, Purchasing, SERVICE};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::HashSet;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const UPDATE: &str = "supply_chain.purchasing.supplier.update";
const PAGES: &str = "supply_chain/purchasing.pages";
const REGISTERED: &str = "supply_chain/purchasing.supplier_registered";
const DEACTIVATED: &str = "supply_chain/purchasing.supplier_deactivated";
const REACTIVATED: &str = "supply_chain/purchasing.supplier_reactivated";

/// Every version 1 event on the supplier's subject, in recording order.
async fn recorded(db: &Db, supplier: i64) -> Result<Vec<(String, String, Value)>> {
    Ok(db
        .get()
        .await?
        .query(
            "SELECT name, event_key, payload FROM base_events \
             WHERE tenant_id=1 AND publisher='supply_chain/purchasing' AND version=1 \
               AND subject=$1 ORDER BY id",
            &[&format!("supplier:{supplier}")],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect())
}

fn names(events: &[(String, String, Value)]) -> Vec<&str> {
    events.iter().map(|(name, _, _)| name.as_str()).collect()
}

fn expect(events: &[(String, String, Value)], wanted: &[&str], label: &str) -> Result<()> {
    if names(events) == wanted {
        Ok(())
    } else {
        Err(format!("supplier status proof: {label}: {:?}", names(events)).into())
    }
}

pub(super) struct Doors<'a> {
    pub(super) pages: &'a PageContracts,
    pub(super) plans: &'a Plans,
    pub(super) agent: &'a Agent<'a>,
    pub(super) agent_scope: &'a Scope,
    pub(super) manager: &'a Scope,
    pub(super) credential: &'a str,
}

impl Doors<'_> {
    /// The Suppliers page's Activate and Deactivate button.
    async fn page(&self, db: &mut Db, input: Value) -> Result<()> {
        self.pages
            .submit(
                db,
                &Call {
                    scope: self.manager,
                    credential: self.credential,
                    service: PAGES,
                    event: "toggle_supplier",
                    contract: UPDATE,
                },
                input,
            )
            .await?;
        Ok(())
    }

    /// A reviewed plan; the preview alone must record nothing.
    async fn plan(&self, db: &mut Db, supplier: i64, input: Value) -> Result<()> {
        let ops = [PlannedOperation {
            key: UPDATE.into(),
            input,
        }];
        let before = recorded(db, supplier).await?.len();
        let review = self.plans.preview(db, self.agent, &ops).await?;
        if review["valid"] != true || recorded(db, supplier).await?.len() != before {
            return Err(format!("supplier status proof: preview {review}").into());
        }
        self.plans
            .commit(db, self.agent_scope, self.agent, &ops)
            .await?;
        Ok(())
    }
}

pub(super) async fn run(db: &mut Db, services: &Services, doors: &Doors<'_>) -> Result<()> {
    let row = db
        .get()
        .await?
        .query_one(
            "SELECT id, party_id FROM supply_chain_purchasing_suppliers \
             WHERE tenant_id=1 AND company_id=1 AND code='PARITY-BROWSER'",
            &[],
        )
        .await?;
    let (id, party): (i64, Option<i64>) = (row.get(0), row.get(1));
    let set = |active: bool| json!({"company_id": 1, "supplier_id": id, "active": active});
    expect(&recorded(db, id).await?, &[REGISTERED], "before any change")?;

    doors.page(db, set(false)).await?;
    let wanted = [REGISTERED, DEACTIVATED];
    expect(&recorded(db, id).await?, &wanted, "page deactivation")?;
    doors.page(db, set(false)).await?;
    expect(&recorded(db, id).await?, &wanted, "page save, same state")?;

    doors.plan(db, id, set(true)).await?;
    let wanted = [REGISTERED, DEACTIVATED, REACTIVATED];
    expect(&recorded(db, id).await?, &wanted, "plan reactivation")?;
    doors
        .plan(
            db,
            id,
            json!({
                "company_id": 1, "supplier_id": id,
                "email": "status@example.test", "expected_email": "",
            }),
        )
        .await?;
    expect(&recorded(db, id).await?, &wanted, "plan save, email only")?;
    doors.plan(db, id, set(true)).await?;
    expect(&recorded(db, id).await?, &wanted, "plan save, same state")?;

    doors.plan(db, id, set(false)).await?;
    let events = recorded(db, id).await?;
    let wanted = [REGISTERED, DEACTIVATED, REACTIVATED, DEACTIVATED];
    expect(&events, &wanted, "plan deactivation")?;
    let keys: HashSet<&str> = events.iter().map(|(_, key, _)| key.as_str()).collect();
    if keys.len() != events.len() {
        return Err("supplier status proof: two transitions share an event key".into());
    }
    let identity = json!({
        "company_id": 1, "supplier_id": id, "party_kind": "company", "party_id": party,
        "code": "PARITY-BROWSER", "name": "Parity browser",
    });
    if party.is_none() || events[3].2 != identity {
        return Err(format!("supplier status proof: payload {}", events[3].2).into());
    }

    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let inactive = match purchasing
        .create_supplier(
            db,
            doors.manager,
            1,
            &NewSupplier {
                code: "STATUS-OFF".into(),
                name: "Created inactive".into(),
                active: false,
                ..NewSupplier::default()
            },
        )
        .await?
    {
        Outcome::Saved(supplier) => supplier,
        _ => return Err("supplier status proof: inactive supplier refused".into()),
    };
    expect(
        &recorded(db, inactive.id).await?,
        &[REGISTERED, DEACTIVATED],
        "supplier created inactive",
    )?;
    crate::stale_pages::run(db, services, doors, inactive.id).await?;
    println!(
        "supplier status proof: page and plan flips record one event each with its own key; \
         preview and unchanged saves record none; created inactive records a deactivation"
    );
    Ok(())
}
