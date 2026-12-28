//! A separate executable keeps the optional contribution out of the normal walkthrough.
#[path = "../shipment_provider.rs"]
mod shipment_provider;

#[tokio::main]
async fn main() -> bilibi_database::Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| bilibi_database::Error::Invalid)?;
    bilibi_supply_chain_walkthrough::run_shipment_lookup(&url).await
}
