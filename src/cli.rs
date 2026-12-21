use anyhow::{Context, Result};
use clap::Parser;
use serde::Serialize;
use std::{
    io::{self, Write},
    path::Path,
};

use crate::{
    config::{Cli, Command, HistoryCommand, Settings},
    desktop::{self, LaunchTarget, SemanticEvent},
    history::{self, SkillRunOutcome},
    model::ModelClient,
    planning::Plan,
    policy::{missing_required_input, validate_plan_for_task},
    skills::{self, catalog},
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
        Command::ValidateSkill { path } => {
            let (id, version, step_count) = skills::validate_manifest_file(&path)?;
            println!(
                "Valid Version 1 skill manifest {}@{} ({} step(s)). Validation only; it was not installed or executed.",
                id,
                version,
                step_count
            );
        }
        Command::InstallSkill { path } => {
            let skill = skills::install_navigation_skill(&path)?;
            println!(
                "Installed immutable navigation skill {}@{} ({}).",
                skill.id,
                skill.version,
                if skill.active { "active" } else { "inactive" }
            );
        }
        Command::ActivateSkill { id, version } => {
            let skill = skills::activate_skill_version(&id, &version)?;
            println!(
                "Activated navigation skill {}@{} for task matching.",
                skill.id, skill.version
            );
        }
        Command::RollbackSkill { id } => {
            let skill = skills::rollback_skill_version(&id)?;
            println!(
                "Rolled back navigation skill {} to version {}.",
                skill.id, skill.version
            );
        }
        Command::ListInstalledSkills => {
            println!(
                "{}",
                serde_json::to_string_pretty(&skills::list_installed_skills()?)?
            );
        }
        Command::RunSkill { path, url } => {
            run_navigation_skill(&path, &url, None).await?;
        }
        Command::RunInstalledSkill { id, version, url } => {
            let path = skills::resolve_installed_skill(&id, &version)?;
            run_navigation_skill(&path, &url, Some((&id, &version))).await?;
        }
        Command::RunTask { task, url } => {
            let (skill, path) = skills::resolve_navigation_skill_for_task(&task)?;
            eprintln!(
                "Matched task to installed skill {}@{}.",
                skill.id, skill.version
            );
            run_navigation_skill(&path, &url, Some((&skill.id, &skill.version))).await?;
        }
        Command::History { action } => match action {
            HistoryCommand::Status => {
                let (enabled, entries) = history::status()?;
                println!(
                    "Skill-run history is {}; {entries} record(s) stored.",
                    if enabled { "enabled" } else { "disabled" }
                );
                println!("At most 100 entries are retained.");
                println!("Only run source, optional skill ID/version, timestamp, and outcome are stored.");
            }
            HistoryCommand::List => {
                println!("{}", serde_json::to_string_pretty(&history::entries()?)?);
            }
            HistoryCommand::Enable => {
                history::set_enabled(true)?;
                println!("Navigation history enabled. Only run source, optional skill ID/version, timestamp, and outcome are stored; task text, URLs, and UI content are excluded. At most 100 entries are kept.");
            }
            HistoryCommand::Disable => {
                history::set_enabled(false)?;
                println!(
                    "Navigation history disabled. Existing entries are retained until cleared."
                );
            }
            HistoryCommand::Clear => {
                if confirm_history_clear()? {
                    let removed = history::clear()?;
                    println!("Deleted {removed} navigation-history record(s).");
                } else {
                    println!("History clear cancelled.");
                }
            }
        },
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
        Command::Navigate { url } => {
            let url = desktop::normalize_navigation_url(&url)?;
            if confirm_navigation(&url)? {
                record_execution_result(
                    execute_navigation(&url).await,
                    history::record_direct_navigation,
                    "Navigation completed, but local history could not be updated",
                    "Could not record the failed navigation in local history",
                )?;
            } else {
                history::record_direct_navigation(SkillRunOutcome::Cancelled)?;
                println!("Navigation cancelled.");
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
        Command::Teach { application } => {
            if confirm_teaching(application)? {
                if let Some(events) = desktop::record_teaching(application).await? {
                    if events.is_empty() {
                        println!("No supported semantic events were captured; nothing was saved.");
                    } else {
                        review_and_save_teaching_trace(application, events)?;
                    }
                }
            } else {
                println!("Teaching cancelled.");
            }
        }
        Command::Plan { task } => {
            if task.trim().is_empty() {
                anyhow::bail!("Task must not be empty");
            }
            let plan = if let Some(question) = missing_required_input(&task) {
                Plan::needs_clarification(question)
            } else {
                let model = ModelClient::new(Settings::from_values(&cli.llama_url, &cli.model)?)?;
                let proposal = model.plan(&task).await?;
                validate_plan_for_task(&task, &proposal)?;
                Plan::from(proposal)
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&PlanOutput {
                    execution: "not_executed",
                    notice: "Planning only. ForgeOS did not interact with desktop applications.",
                    plan,
                })?
            );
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
    matches!(response.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn confirm_navigation(url: &str) -> Result<bool> {
    eprint!(
        "Open {url} in a new Firefox window? This may contact a site, follow redirects, or initiate a download according to Firefox settings. ForgeOS will not enter data or submit forms. [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

async fn run_navigation_skill(
    path: &Path,
    raw_url: &str,
    expected_identity: Option<(&str, &str)>,
) -> Result<()> {
    let (id, version, preconditions) = skills::validate_navigation_skill_file(path)?;
    if expected_identity.is_some_and(|(expected_id, expected_version)| {
        id != expected_id || version != expected_version
    }) {
        anyhow::bail!("Installed skill identity changed while it was being prepared to run");
    }
    let url = desktop::normalize_navigation_url(raw_url)?;
    if confirm_skill_navigation(&id, &version, &preconditions, &url)? {
        record_execution_result(
            execute_navigation(&url).await,
            |outcome| history::record_skill_run(&id, &version, outcome),
            "Skill navigation completed, but local history could not be updated",
            "Could not record the failed skill run in local history",
        )?;
    } else {
        history::record_skill_run(&id, &version, SkillRunOutcome::Cancelled)?;
        println!("Skill run cancelled.");
    }
    Ok(())
}

fn record_execution_result(
    execution: Result<SkillRunOutcome>,
    record: impl FnOnce(SkillRunOutcome) -> Result<()>,
    success_history_context: &'static str,
    failure_history_context: &'static str,
) -> Result<()> {
    match execution {
        Ok(outcome) => record(outcome).context(success_history_context),
        Err(run_error) => {
            if let Err(history_error) = record(SkillRunOutcome::Failed) {
                return Err(run_error)
                    .context(format!("{failure_history_context}: {history_error:#}"));
            }
            Err(run_error)
        }
    }
}

fn confirm_skill_navigation(
    id: &str,
    version: &str,
    preconditions: &[String],
    url: &str,
) -> Result<bool> {
    eprintln!("Validated skill {id}@{version}");
    eprintln!("Plan: open the supplied URL in a new Firefox window, then offer separate URL-bar verification.");
    eprintln!(
        "Declared preconditions: {}",
        serde_json::to_string(preconditions)?
    );
    eprint!(
        "Confirm the declared preconditions are met. Opening {url} may contact a site, follow redirects, or initiate a download according to Firefox settings. ForgeOS will not enter data or submit forms. Continue? [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

async fn execute_navigation(url: &str) -> Result<SkillRunOutcome> {
    let pid = desktop::navigate(url)?;
    if confirm_navigation_verification(url)? {
        let verification = desktop::verify_navigation(url)
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "Firefox navigation process (PID {pid}) was spawned, but URL verification failed: {error:#}"
                )
            })?;
        match verification {
            desktop::NavigationVerification::Verified => {
                println!(
                    "Firefox's address bar exactly matches the requested URL; URL verification passed. No further actions were taken."
                );
                Ok(SkillRunOutcome::UrlVerified)
            }
            desktop::NavigationVerification::Mismatch => {
                println!(
                    "Firefox's address bar did not match the requested URL; navigation is unverified. No further actions were taken."
                );
                Ok(SkillRunOutcome::UrlMismatch)
            }
            desktop::NavigationVerification::AddressBarNotFound => {
                println!(
                    "Could not identify Firefox's accessible address bar; navigation is unverified. No further actions were taken."
                );
                Ok(SkillRunOutcome::AddressBarNotFound)
            }
        }
    } else {
        println!(
            "Spawned Firefox navigation process (PID {pid}). Verification was declined; no further actions were taken."
        );
        Ok(SkillRunOutcome::VerificationDeclined)
    }
}

fn confirm_history_clear() -> Result<bool> {
    eprint!("Delete all stored skill-run history? This cannot be undone. [y/N] ");
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_navigation_verification(url: &str) -> Result<bool> {
    eprint!(
        "Inspect bounded Firefox accessibility roles and toolbar text-entry labels to locate its address bar, then read that value to compare it with {url}? Input labels and the address may contain private information. ForgeOS will not store or send them. [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(observation_confirmed(&response))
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
    matches!(response.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn confirm_teaching(application: LaunchTarget) -> Result<bool> {
    eprint!(
        "Start teaching in the active {} window? Accessible names may contain private or typed text. ForgeOS does not subscribe to keyboard or text-change events and does not read the clipboard or capture screenshots. Saving is a separate step. [y/N] ",
        application.display_name()
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn review_and_save_teaching_trace(
    application: LaunchTarget,
    events: Vec<SemanticEvent>,
) -> Result<()> {
    eprintln!(
        "Review {} semantic events. Choose keep, redact-name (default), or discard for each; type cancel to discard the whole trace.",
        events.len()
    );
    let mut reviewed = Vec::new();
    for (index, mut event) in events.into_iter().enumerate() {
        eprintln!(
            "{}. kind={} role={} name={:?} detail={:?}",
            index + 1,
            event.kind,
            event.role,
            event.name,
            event.detail
        );
        loop {
            eprint!("[k]eep name, [r]edact name, [d]iscard event, cancel whole trace [r]: ");
            io::stderr().flush()?;
            let mut response = String::new();
            if io::stdin().read_line(&mut response)? == 0 {
                println!("Review ended; the temporary teaching trace was discarded.");
                return Ok(());
            }
            match parse_draft_review_choice(&response) {
                Some(DraftReviewChoice::Keep) => {
                    reviewed.push(event);
                    break;
                }
                Some(DraftReviewChoice::Redact) => {
                    event.name = None;
                    reviewed.push(event);
                    break;
                }
                Some(DraftReviewChoice::Discard) => break,
                Some(DraftReviewChoice::Cancel) => {
                    println!("Review cancelled; the temporary teaching trace was discarded.");
                    return Ok(());
                }
                None => eprintln!("Choose k, r, d, or cancel."),
            }
        }
    }

    if reviewed.is_empty() {
        println!("No events remain after review; nothing was saved.");
        return Ok(());
    }

    let name = loop {
        eprint!(
            "Name this reference-only teaching draft (max 120 characters; cancel to discard): "
        );
        io::stderr().flush()?;
        let mut response = String::new();
        if io::stdin().read_line(&mut response)? == 0 {
            println!("Review ended; the temporary teaching trace was discarded.");
            return Ok(());
        }
        if response.trim().eq_ignore_ascii_case("cancel") {
            println!("Review cancelled; the temporary teaching trace was discarded.");
            return Ok(());
        }
        match skills::validate_draft_name(&response) {
            Ok(name) => break name,
            Err(error) => eprintln!("{error}"),
        }
    };

    let draft: skills::TeachingDraft = skills::new_teaching_draft(name, application, reviewed)?;
    println!("Reviewed reference-only draft preview:");
    println!("{}", serde_json::to_string_pretty(&draft)?);
    eprint!("Save this non-executable draft locally? [y/N] ");
    io::stderr().flush()?;
    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    if !launch_confirmed(&response) {
        println!("Draft discarded; nothing was saved.");
        return Ok(());
    }

    let path = skills::save_teaching_draft(&draft)?;
    println!("Saved non-executable teaching draft: {}", path.display());
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DraftReviewChoice {
    Keep,
    Redact,
    Discard,
    Cancel,
}

fn parse_draft_review_choice(input: &str) -> Option<DraftReviewChoice> {
    match input.trim().to_ascii_lowercase().as_str() {
        "k" | "keep" => Some(DraftReviewChoice::Keep),
        "" | "r" | "redact" => Some(DraftReviewChoice::Redact),
        "d" | "discard" => Some(DraftReviewChoice::Discard),
        "cancel" => Some(DraftReviewChoice::Cancel),
        _ => None,
    }
}

#[derive(Serialize)]
struct PlanOutput {
    execution: &'static str,
    notice: &'static str,
    plan: Plan,
}

#[cfg(test)]
mod tests {
    use super::{
        launch_confirmed, observation_confirmed, parse_draft_review_choice, DraftReviewChoice,
    };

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

    #[test]
    fn teaching_review_defaults_to_redaction_and_supports_discard() {
        assert_eq!(
            parse_draft_review_choice(""),
            Some(DraftReviewChoice::Redact)
        );
        assert_eq!(
            parse_draft_review_choice("keep"),
            Some(DraftReviewChoice::Keep)
        );
        assert_eq!(
            parse_draft_review_choice("d\n"),
            Some(DraftReviewChoice::Discard)
        );
        assert_eq!(
            parse_draft_review_choice("cancel"),
            Some(DraftReviewChoice::Cancel)
        );
        assert_eq!(parse_draft_review_choice("unknown"), None);
    }
}
