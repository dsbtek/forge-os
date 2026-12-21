use anyhow::Result;
use clap::Parser;
use serde::Serialize;

use crate::{
    config::{Cli, Command, Settings},
    model::ModelClient,
    planning::Plan,
    policy::{missing_required_input, validate_plan_for_task},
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
            let plan = if let Some(question) = missing_required_input(&task) {
                Plan::needs_clarification(question)
            } else {
                let model =
                    ModelClient::new(Settings::from_values(&cli.llama_url, &cli.model)?)?;
                let proposal = model.plan(&task).await?;
                validate_plan_for_task(&task, &proposal)?;
                Plan::from(proposal)
            };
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
