mod agent;
mod cli;
mod config;
mod desktop;
mod history;
mod learning;
mod mcp;
mod memory;
mod model;
mod observability;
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
    if let Err(err) = cli::run().await {
        tracing::error!(
            error = %err,
            error_chain = %observability::format_error_chain(&err),
            "CLI command failed"
        );
        return Err(err);
    }
    Ok(())
}
