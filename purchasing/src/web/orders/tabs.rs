//! The status tabs above the purchase order list.
use super::super::render;
use super::{label, Orders};
use crate::approvals::TO_APPROVE;
use crate::contributions::ORDERS_PATH;
use bilibi_database::Result;
use bilibi_ui::{params, Html, Tab, Tabs};

pub(super) const TABS: [&str; 9] = [
    "all",
    TO_APPROVE,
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
        // Only an approver has anything to approve.
        let shown: Vec<&str> = TABS
            .into_iter()
            .filter(|tab| *tab != TO_APPROVE || self.approves || self.tab() == TO_APPROVE)
            .collect();
        let hrefs: Vec<_> = shown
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
        let ids: Vec<_> = shown.iter().map(|t| format!("order-tab-{t}")).collect();
        render(&Tabs {
            id: "order-tabs",
            label: "Order statuses",
            class: "",
            tabs: shown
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
