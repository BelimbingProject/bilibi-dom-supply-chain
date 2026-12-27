#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    bilibi_supply_chain_walkthrough::order_email::run(&std::env::var("DATABASE_URL")?).await
}
