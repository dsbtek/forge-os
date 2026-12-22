mod cli;
mod config;
mod desktop;
mod history;
mod model;
mod planning;
mod policy;
mod skills;
mod storage;
mod trace;
mod verification;

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    config::load_dotenv()?;
    cli::run().await
}
