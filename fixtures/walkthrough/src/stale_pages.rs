//! Stale pages: two open pages show the same record and press the same
//! Activate, Deactivate or on/off control one after the other. The second
//! press, from a page drawn before the first one's change, is refused, says
//! the record is already in that state and writes nothing. Proved for
//! suppliers and tax codes (Suppliers), forwarders (Delivery notices) and
//! price agreements; a supplier's stale press also records no status event.
use crate::supplier_status::Doors;
use bilibi_database::{Db, Error};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    NewForwarder, NewPriceAgreement, NewTaxCode, Outcome, Purchasing, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::json;
use std::collections::HashMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Tab = Box<dyn LiveState<Scope, Error>>;
const PAGES: &str = "supply_chain/purchasing.pages";

/// One record with a control that turns it on or off.
struct Case {
    /// What the proof calls it.
    name: &'static str,
    /// The page operation that lists it.
    page: &'static str,
    event: &'static str,
    table: &'static str,
    id: i64,
    /// A labelled button sends the state as `key`; a switch sends it in its value.
    switch: bool,
    /// The sentence after a press that changed the record to `active`.
    now: fn(bool) -> String,
    /// The sentence after a stale press that asked for `active`.
    already: fn(bool) -> String,
}

fn state(active: bool) -> &'static str {
    if active {
        "active"
    } else {
        "inactive"
    }
}

fn on_off(active: bool) -> &'static str {
    if active {
        "on"
    } else {
        "off"
    }
}

/// A page as one browser tab holds it, read once.
async fn open_tab(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    page: &'static str,
) -> Result<Tab> {
    let pages = services.get::<PageService<Scope, Error>>(PAGES)?;
    let mut tab = pages
        .0
        .mount(PageRequest {
            db,
            operation: page,
            scope: Some(manager),
            path: &HashMap::new(),
            query: &HashMap::from([("company".into(), "1".into())]),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or_else(|| format!("stale page proof: the {page} page did not mount"))?;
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

/// Presses the record's control as a tab that showed `!wanted` drew it, and
/// returns the page.
async fn press(
    db: &mut Db,
    tab: &mut Tab,
    doors: &Doors<'_>,
    case: &Case,
    wanted: bool,
) -> Result<String> {
    let click = if case.switch {
        json!({"type": case.event, "id": format!("{}:{}", case.id, on_off(wanted))})
    } else {
        let key = if wanted { "activate" } else { "deactivate" };
        json!({"type": case.event, "id": case.id.to_string(), "key": key})
    };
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

/// The record's `active`, its row version, which any write changes, and how
/// many supplier status events its subject holds (none for other records).
async fn stored(db: &Db, case: &Case) -> Result<(bool, String, i64)> {
    let client = db.get().await?;
    let row = client
        .query_one(
            &format!("SELECT active, xmin::text FROM {} WHERE id=$1", case.table),
            &[&case.id],
        )
        .await?;
    let events: i64 = client
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=1 AND subject=$1 \
               AND publisher='supply_chain/purchasing' AND $2",
            &[&format!("supplier:{}", case.id), &(case.name == "supplier")],
        )
        .await?
        .get(0);
    Ok((row.get(0), row.get(1), events))
}

/// One tab presses the control; the other, still showing the old one, presses
/// it too, before and after its server side read the list again (a reconnect
/// the screen has not caught up with, where setting the opposite of the row
/// read would undo the first press). Then the same the other way round.
async fn prove(db: &mut Db, services: &Services, doors: &Doors<'_>, case: &Case) -> Result<()> {
    let name = case.name;
    let mut first = open_tab(db, services, doors.manager, case.page).await?;
    let mut second = open_tab(db, services, doors.manager, case.page).await?;
    let before = stored(db, case).await?;
    for wanted in [!before.0, before.0] {
        let events = stored(db, case).await?.2;
        let page = press(db, &mut first, doors, case, wanted).await?;
        let saved = stored(db, case).await?;
        let recorded = saved.2 - events == i64::from(name == "supplier");
        if saved.0 != wanted || !recorded || !page.contains(&(case.now)(wanted)) {
            return Err(format!("stale page proof: {name}: first tab to active={wanted}").into());
        }
        for reconnected in [false, true] {
            if reconnected {
                reread(db, &mut second, doors.manager).await?;
            }
            let page = press(db, &mut second, doors, case, wanted).await?;
            let after = stored(db, case).await?;
            if after.0 != wanted {
                return Err(format!(
                    "stale page proof: {name}: a stale press for active={wanted} left active={}",
                    after.0
                )
                .into());
            }
            if after != saved {
                return Err(format!("stale page proof: {name}: a stale press wrote").into());
            }
            let already = (case.already)(wanted);
            // The whole sentence, with no field name in front of it.
            if !page.contains(&already) || page.contains(&format!(": {already}")) {
                return Err(
                    format!("stale page proof: {name}: a stale press gave no reason").into(),
                );
            }
        }
    }
    Ok(())
}

/// `supplier` is the id of supplier STATUS-OFF.
pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    doors: &Doors<'_>,
    supplier: i64,
) -> Result<()> {
    let purchasing = services.get::<Purchasing>(SERVICE)?;
    let manager = doors.manager;
    let vendor: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT min(id) FROM supply_chain_purchasing_suppliers \
             WHERE tenant_id=1 AND company_id=1 AND active",
            &[],
        )
        .await?
        .get(0);
    let tax_code = NewTaxCode {
        code: "STALE-TAX".into(),
        name: "Stale page tax".into(),
        rate: "5".into(),
        active: true,
    };
    let Outcome::Saved(tax_code) = purchasing
        .create_tax_code(db, manager, 1, &tax_code)
        .await?
    else {
        return Err("stale page proof: tax code refused".into());
    };
    let forwarder = NewForwarder {
        code: "STALE-FWD".into(),
        name: "Stale page forwarder".into(),
        ..NewForwarder::default()
    };
    let Outcome::Saved(forwarder) = purchasing
        .create_forwarder(db, manager, 1, &forwarder)
        .await?
    else {
        return Err("stale page proof: forwarder refused".into());
    };
    let agreement = NewPriceAgreement {
        supplier_id: Some(vendor),
        external_item_ref: "STALE-ITEM".into(),
        currency_code: "MYR".into(),
        min_quantity: "0".into(),
        unit_price: "3".into(),
        effective_on: "2026-01-01".into(),
        active: true,
        ..NewPriceAgreement::default()
    };
    let Outcome::Saved(agreement) = purchasing
        .create_price_agreement(db, manager, 1, &agreement)
        .await?
    else {
        return Err("stale page proof: price agreement refused".into());
    };
    let cases = [
        Case {
            name: "supplier",
            page: "suppliers",
            event: "toggle_supplier",
            table: "supply_chain_purchasing_suppliers",
            id: supplier,
            switch: false,
            now: |active| format!("Supplier STATUS-OFF is now {}.", state(active)),
            already: |active| format!("Supplier STATUS-OFF is already {}.", state(active)),
        },
        Case {
            name: "tax code",
            page: "suppliers",
            event: "toggle_tax_code",
            table: "supply_chain_purchasing_tax_codes",
            id: tax_code.id,
            switch: false,
            now: |active| format!("Tax code STALE-TAX is now {}.", state(active)),
            already: |active| format!("Tax code STALE-TAX is already {}.", state(active)),
        },
        Case {
            name: "forwarder",
            page: "deliveries",
            event: "toggle_forwarder",
            table: "supply_chain_purchasing_forwarders",
            id: forwarder.id,
            switch: true,
            now: |active| format!("Forwarder STALE-FWD is now {}.", state(active)),
            already: |active| format!("Forwarder STALE-FWD is already {}.", state(active)),
        },
        Case {
            name: "price agreement",
            page: "prices",
            event: "toggle_agreement",
            table: "supply_chain_purchasing_price_agreements",
            id: agreement.id,
            switch: true,
            now: |active| format!("Price agreement turned {}.", on_off(active)),
            already: |active| format!("This price agreement is already {}.", on_off(active)),
        },
    ];
    for case in &cases {
        prove(db, services, doors, case).await?;
    }
    println!(
        "stale page proof: a second page's stale press on a supplier, tax code, forwarder and \
         price agreement is refused as already done and writes nothing"
    );
    Ok(())
}
