//! Purchase order draft form checks: the supplier, tax code, agreement,
//! currency and item fill choices stay current across form events, company
//! and supplier changes, a change in the companies the buyer may open, and a
//! date change.
use crate::{bootstrap, COMPANY, MANAGER, OTHER_COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderLine, NewPriceAgreement, NewSupplier, NewTaxCode, Outcome, PriceAgreement,
    PriceAgreementChanges, Purchasing, SERVICE,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use bilibi_user::UserService;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

static STEP: AtomicUsize = AtomicUsize::new(0);

fn check(holds: bool, label: &str) -> Result<()> {
    if holds {
        Ok(())
    } else {
        eprintln!("order form proof: {label}");
        Err(Error::Internal)
    }
}

fn saved<T>(outcome: Outcome<T>, what: &str) -> Result<T> {
    match outcome {
        Outcome::Saved(value) => Ok(value),
        Outcome::Refused(refusal) => {
            eprintln!("order form proof: {what} refused: {}", refusal.text());
            Err(Error::Internal)
        }
        Outcome::CompanyArchived => {
            eprintln!("order form proof: {what}: company archived");
            Err(Error::Internal)
        }
    }
}

#[derive(Clone, Default)]
struct Form {
    fields: Map<String, Value>,
}

impl Form {
    fn set(&mut self, key: &str, value: impl Into<String>) {
        self.fields.insert(key.into(), Value::String(value.into()));
    }
    fn drop_supplier_and_taxes(&mut self) {
        self.fields.remove("order[supplier_id]");
        self.fields.retain(|key, _| !key.contains("[tax_code_id]"));
    }
    fn event(&self, kind: &str) -> Value {
        let mut payload = self.fields.clone();
        payload.insert("type".into(), Value::String(kind.into()));
        Value::Object(payload)
    }
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!("name=\"{name}\"");
    let start = html.find(&needle)?;
    let rest = &html[start + needle.len()..];
    let tag = &rest[..rest.find('>')?];
    let marker = "value=\"";
    let start = tag.find(marker)? + marker.len();
    let rest = &tag[start..];
    Some(rest[..rest.find('"')?].to_owned())
}

async fn marker(db: &mut Db, label: &str) -> Result<()> {
    let client = db.get().await?;
    client
        .simple_query(&format!("SELECT 'FM_COUNT_{label}'"))
        .await?;
    Ok(())
}

async fn send(
    db: &mut Db,
    live: &mut Box<dyn LiveState<Scope, Error>>,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Result<String> {
    let n = STEP.fetch_add(1, Ordering::SeqCst) + 1;
    let kind = match &input {
        LiveInput::Refresh => "refresh".to_owned(),
        LiveInput::Params(_) => "params".to_owned(),
        LiveInput::Event(value) => format!(
            "{}-{}",
            value.get("type").and_then(Value::as_str).unwrap_or("?"),
            value
                .get("order[reference]")
                .and_then(Value::as_str)
                .unwrap_or("")
        ),
    };
    println!("STEP {n:02} {kind}");
    marker(db, &format!("START_{n:02}")).await?;
    let body = live
        .update(LiveRequest {
            db,
            scope,
            credential: "walkthrough",
            input,
        })
        .await?;
    marker(db, &format!("END_{n:02}")).await?;
    Ok(body.html)
}

async fn mount_with_company(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    company: &str,
) -> Result<Box<dyn LiveState<Scope, Error>>> {
    let query = HashMap::from([("company".to_owned(), company.to_owned())]);
    let empty = HashMap::new();
    let mut live = pages
        .0
        .mount(PageRequest {
            operation: "orders",
            scope: Some(scope),
            path: &empty,
            query: &query,
            body: &[],
            framed: false,
            db,
        })
        .await?
        .ok_or(Error::NotFound)?;
    send(db, &mut live, scope, LiveInput::Refresh).await?;
    Ok(live)
}

async fn mount(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
) -> Result<Box<dyn LiveState<Scope, Error>>> {
    mount_with_company(db, pages, scope, &COMPANY.to_string()).await
}

async fn set_timezone(db: &mut Db, zone: &str) -> Result<()> {
    let client = db.get().await?;
    for scope_type in ["company", "tenant"] {
        client
            .execute(
                "INSERT INTO base_settings(key,tenant_id,scope_type,scope_id,value,is_encrypted) \
                 VALUES('localization.timezone',$1,$2,$3,to_jsonb($4::text),false) \
                 ON CONFLICT(key,tenant_id,scope_type,scope_id) \
                 DO UPDATE SET value=excluded.value,is_encrypted=excluded.is_encrypted,updated_at=now()",
                &[&TENANT, &scope_type, &COMPANY, &zone],
            )
            .await?;
    }
    Ok(())
}

async fn clear_timezone(db: &mut Db) -> Result<()> {
    let client = db.get().await?;
    client
        .execute(
            "DELETE FROM base_settings WHERE key='localization.timezone' \
             AND tenant_id=$1 AND scope_type IN ('company','tenant')",
            &[&TENANT],
        )
        .await?;
    Ok(())
}

async fn run_kept_choices(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    p: &Purchasing,
    scope: &Scope,
    alpha: i64,
    gear: &PriceAgreement,
) -> Result<()> {
    let mut live = mount(db, pages, scope).await?;
    let open = json!({"type": "open_order"});
    let html = send(db, &mut live, scope, LiveInput::Event(&open)).await?;
    check(
        html.contains("OF-ALPHA") && html.contains("OFVAT") && !html.contains("OF-GAMMA"),
        "opening the order form loads company 1's suppliers and tax codes",
    )?;

    let mut form = Form::default();
    form.set("order[company_id]", COMPANY.to_string());
    form.set("order[supplier_id]", alpha.to_string());
    form.set("order[reference]", "first");
    form.set("order[lines][0][external_item_ref]", "GEAR");
    form.set("order[lines][0][quantity]", "1");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        html.contains("OF-ALPHA")
            && html.contains("OFVAT")
            && input_value(&html, "order[lines][0][unit_price]").as_deref() == Some("4.25"),
        "choosing a supplier and item fills the agreement price 4.25",
    )?;

    saved(
        p.update_price_agreement(
            db,
            scope,
            COMPANY,
            gear.id,
            &PriceAgreementChanges {
                unit_price: Some("6.75".into()),
                ..PriceAgreementChanges::default()
            },
        )
        .await?,
        "update GEAR price",
    )?;
    form.set("order[reference]", "after price change");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        input_value(&html, "order[lines][0][unit_price]").as_deref() == Some("6.75")
            && html.contains("OF-ALPHA")
            && html.contains("OFVAT"),
        "a price agreement change between events reloads the agreement price to 6.75",
    )?;

    form.set("order[reference]", "typing only");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        html.contains("OF-ALPHA")
            && html.contains("OFVAT")
            && input_value(&html, "order[lines][0][unit_price]").as_deref() == Some("6.75"),
        "a reference-only form event keeps the supplier, tax and agreement price choices",
    )?;

    form.set("order[company_id]", OTHER_COMPANY.to_string());
    form.drop_supplier_and_taxes();
    form.set("order[reference]", "company two");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        html.contains("OF-GAMMA")
            && html.contains("OFC2")
            && !html.contains("OF-ALPHA")
            && !html.contains("OFVAT"),
        "changing company replaces the supplier and tax code choices",
    )?;
    Ok(())
}

async fn run_revoked_view(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    admin: &Scope,
    users: &UserService,
    gamma: i64,
) -> Result<()> {
    let mut live = mount(db, pages, scope).await?;
    let open = json!({"type": "open_order"});
    send(db, &mut live, scope, LiveInput::Event(&open)).await?;
    let mut form = Form::default();
    form.set("order[company_id]", OTHER_COMPANY.to_string());
    form.set("order[reference]", "company two");
    form.drop_supplier_and_taxes();
    let payload = form.event("order_form");
    send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    form.set("order[supplier_id]", gamma.to_string());
    form.set("order[reference]", "before revoke");
    form.set("order[lines][0][external_item_ref]", "HIDDEN");
    form.set("order[lines][0][quantity]", "1");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        html.contains("OF-GAMMA")
            && html.contains("OFC2")
            && html.contains("Company two hidden item"),
        "company 2's choices and past item fill show while company 2 is reachable",
    )?;

    users
        .set_desk(db, admin, OTHER_COMPANY, MANAGER, false)
        .await?;
    form.set("order[reference]", "after revoke");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        !html.contains("OF-GAMMA")
            && !html.contains("OFC2")
            && !html.contains("Company two hidden item"),
        "company 2 is no longer reachable: its choices clear and item fills stop",
    )?;

    users
        .set_desk(db, admin, OTHER_COMPANY, MANAGER, true)
        .await?;
    form.set("order[reference]", "after restore");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        html.contains("OF-GAMMA")
            && html.contains("OFC2")
            && html.contains("Company two hidden item"),
        "company 2 is reachable again: its choices and item fill return",
    )?;
    Ok(())
}

async fn run_today(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    alpha: i64,
) -> Result<()> {
    set_timezone(db, "Etc/GMT+12").await?;
    let mut live = mount(db, pages, scope).await?;
    let open = json!({"type": "open_order"});
    send(db, &mut live, scope, LiveInput::Event(&open)).await?;
    let mut form = Form::default();
    form.set("order[company_id]", COMPANY.to_string());
    form.set("order[supplier_id]", alpha.to_string());
    form.set("order[reference]", "low zone");
    form.set("order[lines][0][external_item_ref]", "DAYTIME");
    form.set("order[lines][0][quantity]", "1");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        input_value(&html, "order[lines][0][unit_price]").as_deref() != Some("9"),
        "an agreement starting on the later local date is not live in UTC-12",
    )?;

    set_timezone(db, "Pacific/Kiritimati").await?;
    form.set("order[reference]", "high zone");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        input_value(&html, "order[lines][0][unit_price]").as_deref() == Some("9"),
        "the next event re-reads today and fills the agreement that starts today",
    )?;
    clear_timezone(db).await?;
    Ok(())
}

async fn run_no_company(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
) -> Result<()> {
    let mut live = mount_with_company(db, pages, scope, "").await?;
    let open = json!({"type": "open_order"});
    let html = send(db, &mut live, scope, LiveInput::Event(&open)).await?;
    check(
        html.contains("New purchase order") && !html.contains("OF-ALPHA"),
        "opening the form on All companies shows it with no company",
    )?;
    let mut form = Form::default();
    form.set("order[company_id]", "");
    form.set("order[reference]", "no company");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        html.contains("New purchase order") && !html.contains("OF-ALPHA"),
        "a form event with no company keeps the form open",
    )?;
    let close = json!({"type": "close_order"});
    send(db, &mut live, scope, LiveInput::Event(&close)).await?;
    Ok(())
}

async fn run_switched_fills(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    admin: &Scope,
    users: &UserService,
    gamma: i64,
    alpha: i64,
) -> Result<()> {
    let mut live = mount(db, pages, scope).await?;
    let open = json!({"type": "open_order"});
    send(db, &mut live, scope, LiveInput::Event(&open)).await?;
    let mut form = Form::default();
    form.set("order[company_id]", OTHER_COMPANY.to_string());
    form.set("order[reference]", "company two");
    form.drop_supplier_and_taxes();
    let payload = form.event("order_form");
    send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    form.set("order[supplier_id]", gamma.to_string());
    form.set("order[reference]", "company two item");
    form.set("order[lines][0][external_item_ref]", "HIDDEN");
    form.set("order[lines][0][quantity]", "1");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        input_value(&html, "order[lines][0][description]").as_deref()
            == Some("Company two hidden item")
            && input_value(&html, "order[lines][0][unit]").as_deref() == Some("box")
            && input_value(&html, "order[lines][0][unit_price]").as_deref() == Some("7"),
        "company 2's item fills its description, unit and price",
    )?;
    // The browser posts the server-filled values back on the next event.
    form.set("order[lines][0][description]", "Company two hidden item");
    form.set("order[lines][0][unit]", "box");
    form.set("order[lines][0][unit_price]", "7");

    users
        .set_desk(db, admin, OTHER_COMPANY, MANAGER, false)
        .await?;
    form.set("order[reference]", "company two unavailable");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        !html.contains("OF-GAMMA") && !html.contains("OFC2"),
        "company 2's choices clear when it is no longer reachable",
    )?;

    users
        .set_desk(db, admin, OTHER_COMPANY, MANAGER, true)
        .await?;
    form.set("order[company_id]", COMPANY.to_string());
    form.set("order[reference]", "company one");
    form.drop_supplier_and_taxes();
    let payload = form.event("order_form");
    send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    form.set("order[supplier_id]", alpha.to_string());
    form.set("order[lines][0][external_item_ref]", "A-ITEM");
    form.set("order[reference]", "company one item");
    let payload = form.event("order_form");
    let html = send(db, &mut live, scope, LiveInput::Event(&payload)).await?;
    check(
        input_value(&html, "order[lines][0][description]").as_deref() == Some("Company one item")
            && input_value(&html, "order[lines][0][unit]").as_deref() == Some("each")
            && input_value(&html, "order[lines][0][unit_price]").as_deref() == Some("8.5"),
        "company 1's item replaces the values company 2's fill wrote",
    )?;
    Ok(())
}

pub(super) async fn run(url: &str) -> Result<()> {
    let ctx = bootstrap(url).await?;
    let mut unit = ctx.pool.open();
    let db = &mut unit;
    let manager = &ctx.manager;
    let p = ctx.services.get::<Purchasing>(SERVICE)?;
    let pages = ctx
        .services
        .get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let users = ctx.services.get::<UserService>("core/user.accounts")?;

    let alpha = saved(
        p.create_supplier(
            db,
            manager,
            COMPANY,
            &NewSupplier {
                code: "OF-ALPHA".into(),
                name: "Alpha Supplies".into(),
                ..NewSupplier::default()
            },
        )
        .await?,
        "supplier OF-ALPHA",
    )?;
    let gamma = saved(
        p.create_supplier(
            db,
            manager,
            OTHER_COMPANY,
            &NewSupplier {
                code: "OF-GAMMA".into(),
                name: "Gamma Supplies".into(),
                ..NewSupplier::default()
            },
        )
        .await?,
        "supplier OF-GAMMA",
    )?;
    for (company, code, name, rate) in [
        (COMPANY, "OFVAT", "Company one VAT", "10"),
        (OTHER_COMPANY, "OFC2", "Company two tax", "5"),
    ] {
        saved(
            p.create_tax_code(
                db,
                manager,
                company,
                &NewTaxCode {
                    code: code.into(),
                    name: name.into(),
                    rate: rate.into(),
                    ..NewTaxCode::default()
                },
            )
            .await?,
            &format!("tax {code}"),
        )?;
    }
    let gear = saved(
        p.create_price_agreement(
            db,
            manager,
            COMPANY,
            &NewPriceAgreement {
                supplier_id: Some(alpha.id),
                external_item_ref: "GEAR".into(),
                currency_code: "MYR".into(),
                min_quantity: "1".into(),
                unit_price: "4.25".into(),
                effective_on: "2020-01-01".into(),
                active: true,
                ..NewPriceAgreement::default()
            },
        )
        .await?,
        "GEAR price agreement",
    )?;
    let now = jiff::Timestamp::now();
    let low = now
        .to_zoned(jiff::tz::TimeZone::get("Etc/GMT+12").map_err(|_| Error::Internal)?)
        .date();
    let high = now
        .to_zoned(jiff::tz::TimeZone::get("Pacific/Kiritimati").map_err(|_| Error::Internal)?)
        .date();
    check(low < high, "UTC-12 and UTC+14 have different local dates")?;
    saved(
        p.create_price_agreement(
            db,
            manager,
            COMPANY,
            &NewPriceAgreement {
                supplier_id: Some(alpha.id),
                external_item_ref: "DAYTIME".into(),
                currency_code: "MYR".into(),
                min_quantity: "1".into(),
                unit_price: "9.00".into(),
                effective_on: high.to_string(),
                active: true,
                ..NewPriceAgreement::default()
            },
        )
        .await?,
        "DAYTIME price agreement",
    )?;
    let seeded = saved(
        p.create_order(
            db,
            manager,
            OTHER_COMPANY,
            &NewOrder {
                supplier_id: Some(gamma.id),
                currency_code: "MYR".into(),
                reference: "OF-SEED".into(),
                lines: vec![NewOrderLine {
                    description: "Company two hidden item".into(),
                    external_item_ref: "HIDDEN".into(),
                    quantity: "1".into(),
                    unit: "box".into(),
                    unit_price: "7.00".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?,
        "company two seed order",
    )?;
    saved(
        p.submit_order(db, manager, OTHER_COMPANY, seeded.id)
            .await?,
        "submit company two seed order",
    )?;
    saved(
        p.send_order(db, manager, OTHER_COMPANY, seeded.id).await?,
        "send company two seed order",
    )?;
    let seeded_one = saved(
        p.create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                supplier_id: Some(alpha.id),
                currency_code: "MYR".into(),
                reference: "OF-SEED-ONE".into(),
                lines: vec![NewOrderLine {
                    description: "Company one item".into(),
                    external_item_ref: "A-ITEM".into(),
                    quantity: "1".into(),
                    unit: "each".into(),
                    unit_price: "8.50".into(),
                    ..NewOrderLine::default()
                }],
                ..NewOrder::default()
            },
        )
        .await?,
        "company one seed order",
    )?;
    saved(
        p.submit_order(db, manager, COMPANY, seeded_one.id).await?,
        "submit company one seed order",
    )?;
    saved(
        p.send_order(db, manager, COMPANY, seeded_one.id).await?,
        "send company one seed order",
    )?;

    run_kept_choices(db, &pages, &p, manager, alpha.id, &gear).await?;
    run_revoked_view(db, &pages, manager, &ctx.admin, &users, gamma.id).await?;
    run_today(db, &pages, manager, alpha.id).await?;
    run_no_company(db, &pages, manager).await?;
    run_switched_fills(db, &pages, manager, &ctx.admin, &users, gamma.id, alpha.id).await?;
    println!("Purchase order form proof passed.");
    Ok(())
}
