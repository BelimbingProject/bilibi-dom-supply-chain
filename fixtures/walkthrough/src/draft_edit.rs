//! Two tabs on the same draft: the second must not undo the first correction.
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct Edit {
    pub service: &'static str,
    pub operation: &'static str,
    pub id: i64,
    pub original: &'static str,
    pub quantity: String,
    pub save: Value,
}

async fn send(
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    live: &mut dyn LiveState<Scope, Error>,
    input: LiveInput<'_>,
) -> Result<LiveBody> {
    live.update(LiveRequest {
        db,
        scope,
        credential,
        input,
    })
    .await
}

pub(super) async fn prove(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    credential: &str,
    edit: Edit,
) -> Result<()> {
    let pages = services.get::<PageService<Scope, Error>>(edit.service)?;
    let path = HashMap::from([("id".into(), edit.id.to_string())]);
    let open = json!({"type":format!("edit_{}",edit.operation)});
    let mut tabs = Vec::new();
    for _ in 0..2 {
        let mut tab = pages
            .0
            .mount(PageRequest {
                db,
                operation: edit.operation,
                scope: Some(scope),
                path: &path,
                query: &HashMap::new(),
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        send(db, scope, credential, &mut *tab, LiveInput::Refresh).await?;
        let form = send(db, scope, credential, &mut *tab, LiveInput::Event(&open)).await?;
        if !form
            .html
            .contains(&format!("data-submit-event=\"update_{}\"", edit.operation))
            || !form.html.contains(edit.original)
        {
            eprintln!(
                "{} editor did not open with the saved values",
                edit.operation
            );
            return Err(Error::Internal);
        }
        tabs.push(tab);
    }
    let mut invalid = edit.save.clone();
    invalid[edit.quantity.as_str()] = json!("invalid-quantity");
    let refused = send(
        db,
        scope,
        credential,
        &mut *tabs[0],
        LiveInput::Event(&invalid),
    )
    .await?;
    if !refused.html.contains("invalid-quantity") {
        eprintln!("{} lost a refused value", edit.operation);
        return Err(Error::Internal);
    }
    let saved = send(
        db,
        scope,
        credential,
        &mut *tabs[0],
        LiveInput::Event(&edit.save),
    )
    .await?;
    if saved
        .html
        .contains(&format!("data-submit-event=\"update_{}\"", edit.operation))
    {
        eprintln!("{} correction was refused", edit.operation);
        return Err(Error::Internal);
    }
    let mut stale = edit.save;
    stale[edit.quantity.as_str()] = json!("2");
    let refused = send(
        db,
        scope,
        credential,
        &mut *tabs[1],
        LiveInput::Event(&stale),
    )
    .await?;
    if !refused.html.contains(bilibi_ui::stale_record()) {
        eprintln!("{} allowed an outdated correction", edit.operation);
        return Err(Error::Internal);
    }
    Ok(())
}
