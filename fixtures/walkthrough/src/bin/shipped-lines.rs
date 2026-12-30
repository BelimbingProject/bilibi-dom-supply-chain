//! Requires both Commerce and Supply Chain on a fresh disposable database.
#[tokio::main]
async fn main() -> bilibi_database::Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| bilibi_database::Error::Invalid)?;
    bilibi_supply_chain_walkthrough::run_shipped_lines(&url).await
}
