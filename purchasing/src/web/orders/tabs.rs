//! The status tabs above the purchase order list.
use super::super::render;
use super::{label, Orders};
use crate::contributions::ORDERS_PATH;
use bilibi_database::Result;
use bilibi_ui::{params, Html, Tab, Tabs};

pub(super) const TABS: [&str; 8] = [
    "all",
    "draft",
    "submitted",
    "approved",
    "sent",
    "partially_received",
    "closed",
    "cancelled",
];

impl Orders {
    pub(super) fn tabs(&self) -> Result<Html> {
        let hrefs: Vec<_> = TABS
            .iter()
            .map(|t| {
                let mut query = self.list.to_params();
                query.insert("status".into(), (*t).into());
                query.remove("page");
                if let Some(company) = &self.company_query {
                    query.insert("company".into(), company.clone());
                }
                params::address(ORDERS_PATH, &query)
            })
            .collect();
        let ids: Vec<_> = TABS.iter().map(|t| format!("order-tab-{t}")).collect();
        render(&Tabs {
            id: "order-tabs",
            label: "Order statuses",
            class: "",
            tabs: TABS
                .iter()
                .zip(&hrefs)
                .zip(&ids)
                .map(|((t, h), id)| Tab {
                    id,
                    ..Tab::patch(
                        h,
                        &if *t == "all" { "All".into() } else { label(t) },
                        self.tab() == *t,
                    )
                })
                .collect(),
        })
    }
}
