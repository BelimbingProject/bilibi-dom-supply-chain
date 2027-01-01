//! Walkthrough executable for Warehouse bay follow-ups with the fixture
//! `commerce/sales.delivery_drafts` port registered.
#[path = "../delivery_draft_provider.rs"]
mod delivery_draft_provider;

#[tokio::main]
async fn main() -> bilibi_database::Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| bilibi_database::Error::Invalid)?;
    bilibi_supply_chain_walkthrough::run_bay_followups(&url).await
}
