//! Fixture contribution for the shipment-lookup executable only.
use bilibi_database::Error;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_supply_chain_warehouse::{
    ExternalShipment, ExternalShipmentFuture, ExternalShipmentLine, ExternalShipmentPage,
    ExternalShipmentProvider, ExternalShipmentQuery, ExternalShipments, PostedSlip,
    ShipmentWarning, CONFIGURE, EXTERNAL_SHIPMENTS, MODULE, VIEW,
};
use bilibi_tenancy::Scope;
use std::time::SystemTime;
use tokio_postgres::Client;

struct Reader;

impl ExternalShipmentProvider for Reader {
    fn read<'a>(
        &'a self,
        client: &'a Client,
        scope: &'a Scope,
        query: ExternalShipmentQuery<'a>,
    ) -> ExternalShipmentFuture<'a> {
        Box::pin(async move {
            bilibi_company::authorize_work_target(client, scope, query.company_id, VIEW).await?;
            // Simulate a source with a narrower audience than the orders page.
            if scope.tenant() != 1
                || query.company_id != 1
                || !bilibi_authz::holds_proof(client, scope, CONFIGURE).await?
            {
                return Ok(None);
            }
            assert!(query.page >= 1 && query.page_size > 0);
            let needle = query.search.to_lowercase();
            let warning = match needle.as_str() {
                "offline" => return Err(Error::Refused("private diagnostic".into())),
                "partial" => Some(ShipmentWarning::Incomplete),
                "late" => Some(ShipmentWarning::Stale),
                _ => None,
            };
            let mut matches = Vec::new();
            for i in 1..=8 {
                let number = format!("EXT-{i:02}");
                let po = format!("PO-{i:02}");
                let customer = "Harbour & Co";
                if ![&number, &po, customer]
                    .iter()
                    .any(|v| v.to_lowercase().contains(&needle))
                {
                    continue;
                }
                matches.push(ExternalShipment {
                    number,
                    customer_po: Some(po),
                    customer: customer.into(),
                    linked_order_key: Some("1:8009".into()),
                    read_at: SystemTime::now(),
                    compared_at: Some(SystemTime::now()),
                    state: "Partly shipped".into(),
                    shipping_instruction: "Check the seal before dispatch.".into(),
                    lines: vec![ExternalShipmentLine {
                        number: 1,
                        item: "Filter <blue>".into(),
                        unit: "pcs".into(),
                        ordered: 14.into(),
                        remaining: 6.into(),
                        posted_slips: vec![
                            PostedSlip {
                                number: "SL-A".into(),
                                quantity: 3.into(),
                            },
                            PostedSlip {
                                number: "SL-B".into(),
                                quantity: 5.into(),
                            },
                        ],
                    }],
                });
            }
            let offset = query.page.saturating_sub(1).saturating_mul(query.page_size);
            Ok(Some(ExternalShipmentPage {
                total: matches.len() as u64,
                warning,
                orders: matches
                    .into_iter()
                    .skip(usize::try_from(offset).unwrap_or(usize::MAX))
                    .take(usize::try_from(query.page_size).unwrap_or(usize::MAX))
                    .collect(),
            }))
        })
    }
}

inventory::submit! {
    Contribution::new(EXTERNAL_SHIPMENTS, "supply_chain/warehouse.fixture_shipments",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &ExternalShipments { provider: &Reader })
}
