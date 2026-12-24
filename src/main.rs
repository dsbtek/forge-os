mod agent;
mod cli;
mod config;
mod desktop;
mod history;
mod learning;
mod mcp;
mod memory;
mod model;
mod planning;
mod policy;
mod service;
mod skills;
mod storage;
mod trace;
mod verification;
mod voice;

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    config::load_dotenv()?;
    cli::run().await
}
