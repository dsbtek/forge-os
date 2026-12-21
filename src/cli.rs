use anyhow::Result;
use clap::Parser;
use serde::Serialize;

use crate::{
    config::{Cli, Command, Settings},
    model::ModelClient,
    planning::{Plan, PlanRequest},
    policy::validate_plan,
    skills::catalog,
};

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::CheckModel => {
            let model = ModelClient::new(Settings::from_values(&cli.llama_url, &cli.model)?)?;
            model.check_health().await?;
            println!("Configured model server is reachable.");
        }
        Command::Skills => {
            println!("{}", serde_json::to_string_pretty(&catalog())?);
        }
        Command::Plan { task } => {
            if task.trim().is_empty() {
                anyhow::bail!("Task must not be empty");
            }
            let model = ModelClient::new(Settings::from_values(&cli.llama_url, &cli.model)?)?;
            let proposal = model.plan(&task).await?;
            validate_plan(&proposal)?;
            let plan = Plan::from(proposal);
            println!("{}", serde_json::to_string_pretty(&PlanOutput {
                execution: "not_executed",
                notice: "Planning only. ForgeOS did not interact with desktop applications.",
                plan,
            })?);
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct PlanOutput {
    execution: &'static str,
    notice: &'static str,
    plan: Plan,
}
