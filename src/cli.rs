use anyhow::Result;
use clap::Parser;
use serde::Serialize;
use std::io::{self, Write};

use crate::{
    config::{Cli, Command, Settings},
    desktop::{self, LaunchTarget, Observation},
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
        Command::Launch { application } => {
            if confirm_launch(application)? {
                let pid = desktop::launch(application)?;
                println!(
                    "Started {} launcher process (PID {pid}). Application readiness is not verified.",
                    application.display_name()
                );
            } else {
                println!("Launch cancelled.");
            }
        }
        Command::Observe { application } => {
            if confirm_observation(application)? {
                let observation = desktop::observe(application).await?;
                println!("{}", serde_json::to_string_pretty(&observation)?);
            } else {
                println!("Observation cancelled.");
            }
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

fn confirm_launch(application: LaunchTarget) -> Result<bool> {
    eprint!("Launch {}? [y/N] ", application.display_name());
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn launch_confirmed(response: &str) -> bool {
    matches!(
        response.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    )
}

fn confirm_observation(application: LaunchTarget) -> Result<bool> {
    eprint!(
        "Read accessible names and roles in the active {} window? UI labels may contain private information. ForgeOS will not store or send the result. [y/N] ",
        application.display_name()
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(observation_confirmed(&response))
}

fn observation_confirmed(response: &str) -> bool {
    matches!(
        response.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    )
}

#[derive(Serialize)]
struct PlanOutput {
    execution: &'static str,
    notice: &'static str,
    plan: Plan,
}

#[cfg(test)]
mod tests {
    use super::{launch_confirmed, observation_confirmed};

    #[test]
    fn launch_requires_explicit_yes() {
        assert!(launch_confirmed("y\n"));
        assert!(launch_confirmed("YES\n"));
        assert!(!launch_confirmed(""));
        assert!(!launch_confirmed("no\n"));
    }

    #[test]
    fn observation_requires_explicit_yes() {
        assert!(observation_confirmed("y\n"));
        assert!(observation_confirmed("YES\n"));
        assert!(!observation_confirmed(""));
        assert!(!observation_confirmed("no\n"));
    }
}
