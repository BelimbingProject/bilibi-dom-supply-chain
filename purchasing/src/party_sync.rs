//! One supplier is the Core party plus the vendor relationship. Finance
//! publishes `finance/payables.vendor_registered` when it records a supplier;
//! this subscriber keeps a purchasing row so orders can name it. The list
//! also reads the relationship directly, so the row is visible before delivery.
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Error};
use bilibi_events::{Event, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_postgres::Transaction;

use crate::MODULE;

pub(crate) const SUPPLIER_REGISTERED: &str = "supply_chain/purchasing.supplier_registered";
const VENDOR_REGISTERED: &str = "finance/payables.vendor_registered";

inventory::submit! {
    Contribution::new(SUBSCRIBERS, "supply_chain/purchasing.vendor_registered", Provenance {
        module: MODULE,
        source: file!(),
        line: line!(),
    }, &Subscriber {
        events: &[On { event: VENDOR_REGISTERED, versions: &[1] }],
        handler: &VendorRegistered,
    })
}

#[derive(Deserialize)]
struct Registered {
    company_id: i64,
    party_kind: String,
    party_id: i64,
    code: String,
    name: String,
}

struct VendorRegistered;
impl Subscribe for VendorRegistered {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let registered: Registered =
                serde_json::from_value(event.payload.clone()).map_err(|_| Error::Invalid)?;
            if !matches!(registered.party_kind.as_str(), "company" | "person") {
                return Ok(Vec::new());
            }
            let tenant = scope.tenant();
            let existing = tx
                .query_opt(
                    "SELECT id FROM supply_chain_purchasing_suppliers \
                     WHERE tenant_id=$1 AND company_id=$2 AND party_kind=$3 AND party_id=$4",
                    &[
                        &tenant,
                        &registered.company_id,
                        &registered.party_kind,
                        &registered.party_id,
                    ],
                )
                .await?;
            if existing.is_some() {
                return Ok(Vec::new());
            }
            let mut code: String = registered.code.chars().take(50).collect();
            if code.trim().is_empty() {
                code = registered.party_id.to_string();
            }
            let taken = tx
                .query_opt(
                    "SELECT 1 FROM supply_chain_purchasing_suppliers WHERE company_id=$1 AND code=$2",
                    &[&registered.company_id, &code],
                )
                .await?
                .is_some();
            if taken {
                let suffix = format!("-{}", registered.party_id);
                let room = 50usize.saturating_sub(suffix.chars().count());
                code = format!("{}{suffix}", code.chars().take(room).collect::<String>());
            }
            let name: String = registered.name.chars().take(200).collect();
            let row = tx
                .query_one(
                    "INSERT INTO supply_chain_purchasing_suppliers(tenant_id,company_id,code,name,active,party_kind,party_id,inserted_at,updated_at) \
                     VALUES($1,$2,$3,$4,true,$5,$6,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC') \
                     RETURNING id, to_jsonb(supply_chain_purchasing_suppliers)",
                    &[
                        &tenant,
                        &registered.company_id,
                        &code,
                        &name,
                        &registered.party_kind,
                        &registered.party_id,
                    ],
                )
                .await?;
            let id: i64 = row.get(0);
            let new: Value = row.get(1);
            Ok(vec![Change {
                kind: "supply_chain.purchasing.supplier".into(),
                id,
                old: json!({}),
                new,
            }])
        })
    }
}
