//! Resolves registered `EMBEDS` panels for a Purchasing order or return.
use super::lists::{columns, table};
use super::RecordPanel;
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::contributions::Viewer;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::ParamNames, page::PanelSpec, params, ColumnsOutcome, EmptyState, Field, FlexRow,
    Html, ListColumns, ListSpec, ListState, SortDir,
};
use serde_json::Value;
use std::collections::HashMap;

pub(super) const HEADER_ACTION_SLOT: &str = "record.purchasing_order.actions";

#[derive(Template)]
#[template(path = "order_actions.html")]
pub(super) struct Actions {
    pub(super) contact: Option<(Field, Html)>,
    pub(super) receiving_note: Option<&'static str>,
    pub(super) buttons: Vec<Html>,
    pub(super) forms: Vec<ActionForm>,
    pub(super) final_status: Option<String>,
    pub(super) forbidden: bool,
    pub(super) show_row: bool,
}

pub(super) struct ActionForm {
    pub(super) id: &'static str,
    pub(super) action: Field,
    pub(super) reason: Field,
    pub(super) button: Html,
}

pub(super) struct Grid {
    pub(super) columns: ListColumns,
    pub(super) list: ListState,
    pub(super) id: &'static str,
    pub(super) event: &'static str,
}

impl Grid {
    pub(super) fn new(
        id: &'static str,
        event: &'static str,
        prefix: &str,
        cols: &[(&str, &str)],
        right: &[&str],
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let spec = ListSpec {
            sortable: cols
                .iter()
                .map(|(id, _)| ((*id).into(), SortDir::Asc))
                .collect(),
            default_sort: Some(cols[0].0.into()),
            param_names: ParamNames {
                sort_by: format!("{prefix}_sort"),
                sort_dir: format!("{prefix}_dir"),
                ..ParamNames::default()
            },
            omit_defaults: true,
            ..ListSpec::default()
        }
        .shared()
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            columns: ListColumns::mount(id, columns(cols, right)).map_err(|_| Error::Internal)?,
            list: ListState::parse(query, spec).map_err(|_| Error::Internal)?,
            id,
            event,
        })
    }

    pub(super) fn event(&mut self, payload: &Value) -> Result<()> {
        if let ColumnsOutcome::Sort(c) = self.columns.handle(
            &params::string_values_checked(payload, params::FIELD_LIMIT)
                .map_err(bilibi_database::Error::refused)?,
        ) {
            self.list.next_sort(&c);
        }
        Ok(())
    }

    pub(super) fn table(
        &self,
        caption: &str,
        rows: Vec<FlexRow>,
        empty: EmptyState,
    ) -> Result<Html> {
        table(
            self.id,
            caption,
            self.event,
            &self.columns,
            &self.list,
            rows,
            false,
            empty,
        )
    }
}

#[derive(Clone)]
pub(super) struct HostedPanel {
    pub(super) slot: &'static str,
    pub(super) spec: PanelSpec,
}

/// The panels of one record that the viewer may open.
pub(super) async fn resolve_panels(
    db: &Db,
    scope: &Scope,
    available: &[RecordPanel],
    kind: &str,
    id: i64,
    company_id: i64,
    status: &str,
) -> Result<Vec<HostedPanel>> {
    let available: Vec<&RecordPanel> = available.iter().filter(|p| p.kind == kind).collect();
    if available.is_empty() {
        return Ok(Vec::new());
    }
    let (held, is_operator, is_owner) = {
        let c = db.get().await?;
        let held = bilibi_authz::effective_capabilities(&**c, scope).await?;
        let is_operator = match bilibi_tenancy::prove_operator(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        let is_owner = match bilibi_tenancy::prove_owner(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        (held, is_operator, is_owner)
    };
    let viewer = Viewer {
        capabilities: &held,
        operator: is_operator,
        owner: is_owner,
    };
    Ok(available
        .into_iter()
        .filter(|panel| panel.access.admits(&viewer))
        .map(|panel| HostedPanel {
            slot: panel.slot,
            spec: PanelSpec {
                id: panel.id.clone(),
                embed: panel.embed.into(),
                path: [
                    ("id".into(), id.to_string()),
                    ("company_id".into(), company_id.to_string()),
                    ("status".into(), status.to_owned()),
                    ("panel".into(), panel.id.clone()),
                ]
                .into(),
                query: HashMap::new(),
            },
        })
        .collect())
}
