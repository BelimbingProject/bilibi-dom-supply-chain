//! Supplier status events: each flip of `active` records one
//! `supplier_deactivated` or `supplier_reactivated` event with a key of its
//! own, from the Suppliers page and from a reviewed plan alike; a preview, a
//! save that leaves `active` alone and a refused request for the state the
//! supplier already has record none; and a supplier created
//! inactive records its registration and then one deactivation. Two open
//! Suppliers pages then press the same button one after the other: the second,
//! stale press is refused and changes nothing.
use crate::parity::Agent;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlannedOperation, Plans},
};
use bilibi_database::{Db, Error};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{NewSupplier, Outcome, Purchasing, SERVICE};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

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
    let saved = stored(db, id).await?;
    if doors.page(db, set(false)).await.is_ok() || stored(db, id).await? != saved {
        return Err("supplier status proof: the page set the state it already had".into());
    }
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
    let saved = stored(db, id).await?;
    if doors.plan(db, id, set(true)).await.is_ok() || stored(db, id).await? != saved {
        return Err("supplier status proof: a plan set the state it already had".into());
    }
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
    stale_tab(db, services, doors, inactive.id).await?;
    println!(
        "supplier status proof: page and plan flips record one event each with its own key; \
         a preview and a refused same-state save record none; created inactive records a \
         deactivation; a stale tab's Activate or Deactivate is refused and changes nothing"
    );
    Ok(())
}

type Tab = Box<dyn LiveState<Scope, Error>>;

/// A Suppliers page as one browser tab holds it, read once.
async fn open_tab(db: &mut Db, services: &Services, manager: &Scope) -> Result<Tab> {
    let pages = services.get::<PageService<Scope, Error>>(PAGES)?;
    let mut tab = pages
        .0
        .mount(PageRequest {
            db,
            operation: "suppliers",
            scope: Some(manager),
            path: &HashMap::new(),
            query: &HashMap::from([("company".into(), "1".into())]),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or("supplier status proof: the Suppliers page did not mount")?;
    reread(db, &mut tab, manager).await?;
    Ok(tab)
}

/// The tab's server side reads the list again, as a reconnect does.
async fn reread(db: &mut Db, tab: &mut Tab, manager: &Scope) -> Result<()> {
    tab.update(LiveRequest {
        db,
        scope: manager,
        credential: "walkthrough",
        input: LiveInput::Refresh,
    })
    .await?;
    Ok(())
}

/// Presses the supplier's button as the tab drew it and returns the page.
async fn press(
    db: &mut Db,
    tab: &mut Tab,
    doors: &Doors<'_>,
    supplier: i64,
    button: &str,
) -> Result<String> {
    let click = json!({"type": "toggle_supplier", "id": supplier.to_string(), "key": button});
    Ok(tab
        .update(LiveRequest {
            db,
            scope: doors.manager,
            credential: doors.credential,
            input: LiveInput::Event(&click),
        })
        .await?
        .html)
}

/// The supplier's `active` and its row version, which any write changes.
async fn stored(db: &Db, supplier: i64) -> Result<(bool, String)> {
    let row = db
        .get()
        .await?
        .query_one(
            "SELECT active, xmin::text FROM supply_chain_purchasing_suppliers WHERE id=$1",
            &[&supplier],
        )
        .await?;
    Ok((row.get(0), row.get(1)))
}

/// Two tabs show the same supplier. One presses the button; the other, still
/// showing the old button, presses it too, before and after its server side
/// read the list again (a reconnect the screen has not caught up with, where
/// setting the opposite of the row read would undo the first press). Each
/// stale press must leave the supplier as the first set it, write nothing,
/// record no event and say why.
async fn stale_tab(db: &mut Db, services: &Services, doors: &Doors<'_>, id: i64) -> Result<()> {
    let mut first = open_tab(db, services, doors.manager).await?;
    let mut second = open_tab(db, services, doors.manager).await?;
    let mut wanted = vec![REGISTERED, DEACTIVATED];
    for (button, event, active, state) in [
        ("activate", REACTIVATED, true, "active"),
        ("deactivate", DEACTIVATED, false, "inactive"),
    ] {
        let page = press(db, &mut first, doors, id, button).await?;
        wanted.push(event);
        expect(&recorded(db, id).await?, &wanted, button)?;
        let saved = stored(db, id).await?;
        if saved.0 != active || !page.contains(&format!("Supplier STATUS-OFF is now {state}.")) {
            return Err(format!("supplier status proof: first tab {button}").into());
        }
        for reconnected in [false, true] {
            if reconnected {
                reread(db, &mut second, doors.manager).await?;
            }
            let page = press(db, &mut second, doors, id, button).await?;
            let after = stored(db, id).await?;
            if after.0 != active {
                return Err(format!(
                    "supplier status proof: a stale tab's {button} left the supplier active={}",
                    after.0
                )
                .into());
            }
            expect(&recorded(db, id).await?, &wanted, "stale tab")?;
            if after != saved {
                return Err(format!("supplier status proof: stale {button} wrote the row").into());
            }
            if !page.contains(&format!("Supplier STATUS-OFF is already {state}.")) {
                return Err(format!("supplier status proof: stale {button} gave no reason").into());
            }
        }
    }
    Ok(())
}
