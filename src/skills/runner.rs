use anyhow::{bail, Context, Result};

use crate::{
    desktop::{self, DesktopAdapter, LaunchTarget, PlatformDesktopAdapter},
    history::SkillRunOutcome,
    policy::tool_config::{self, ToolId},
    skills::manifest::{
        SkillManifest, SkillOperation, SkillStep, VerificationCondition,
    },
    trace::{ExecutionTrace, LifecycleStage, StageStatus},
    verification::{self, CheckStatus},
};

#[derive(Debug)]
pub struct SkillExecutionReport {
    pub outcome: SkillRunOutcome,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub trace: ExecutionTrace,
}

/// Ensure every step and verification check in `manifest` is supported by the current runtime.
pub fn validate_executable_manifest(manifest: &SkillManifest) -> Result<()> {
    for step in &manifest.steps {
        match step.operation {
            SkillOperation::AppLaunch => {
                let _ = parse_launch_target(step)?;
            }
            SkillOperation::UiObserve => {
                let _ = parse_optional_launch_target(step, manifest)?;
            }
            SkillOperation::BrowserNavigate => {}
            SkillOperation::TaskVerify => {}
            SkillOperation::UiActivate
            | SkillOperation::UiTypeText
            | SkillOperation::DocumentCreate
            | SkillOperation::DocumentEdit
            | SkillOperation::WebSearch
            | SkillOperation::WorkspaceRead
            | SkillOperation::WorkspaceWrite => {
                bail!(
                    "Skill step '{}' uses operation '{}', which is not yet executable by the runtime",
                    step.id,
                    step.operation.as_str()
                );
            }
        }
    }
    for check in &manifest.verification {
        match check.condition {
            VerificationCondition::UrlExactMatches | VerificationCondition::FileExists => {}
            VerificationCondition::WindowTitleMatches
            | VerificationCondition::UrlOriginMatches
            | VerificationCondition::DocumentTextContains => {
                bail!(
                    "Skill verification '{}' uses condition {:?}, which is not yet executable by the runtime",
                    check.id,
                    check.condition
                );
            }
        }
    }
    Ok(())
}

/// Execute a validated multi-step skill manifest with per-step policy authorization,
/// bounded retries, Ctrl+C cancellation checks, and verification.
pub async fn execute_skill<F, V>(
    manifest: &SkillManifest,
    task_url: Option<&str>,
    confirm_step_fn: F,
    confirm_verify_fn: V,
) -> Result<SkillExecutionReport>
where
    F: Fn(&SkillStep, &str) -> Result<bool>,
    V: Fn(&str) -> Result<bool>,
{
    validate_executable_manifest(manifest)?;

    let mut trace = ExecutionTrace::new();
    trace.record(
        LifecycleStage::Accept,
        StageStatus::Ok,
        format!("Prepared skill {}@{} ({} step(s))", manifest.id, manifest.version, manifest.steps.len()),
    );

    let normalized_url = match task_url {
        Some(raw) => Some(desktop::normalize_navigation_url(raw)?),
        None => None,
    };

    let adapter = PlatformDesktopAdapter;
    let total_steps = manifest.steps.len();
    let mut completed_steps = 0usize;

    for step in &manifest.steps {
        // Check for user Ctrl+C cancellation before starting each step.
        let cancelled = tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c() => true,
            _ = std::future::ready(()) => false,
        };
        if cancelled {
            trace.record(
                LifecycleStage::Execute,
                StageStatus::Denied,
                format!("Cancelled by user before step '{}'", step.id),
            );
            let outcome = if completed_steps > 0 {
                SkillRunOutcome::PartiallySucceeded
            } else {
                SkillRunOutcome::Cancelled
            };
            return Ok(SkillExecutionReport {
                outcome,
                completed_steps,
                total_steps,
                trace,
            });
        }

        let (tool_id, summary) = match step.operation {
            SkillOperation::AppLaunch => {
                let target = parse_launch_target(step)?;
                (
                    ToolId::AppLaunch,
                    format!("Launch {}", target.display_name()),
                )
            }
            SkillOperation::UiObserve => {
                let target = parse_optional_launch_target(step, manifest)?;
                (
                    ToolId::UiObserve,
                    format!("Observe {} active window", target.display_name()),
                )
            }
            SkillOperation::BrowserNavigate => {
                let url = normalized_url
                    .as_deref()
                    .context("browser.navigate step requires a task URL")?;
                (
                    ToolId::BrowserNavigate,
                    format!("Open {url} in Firefox"),
                )
            }
            SkillOperation::TaskVerify => {
                completed_steps += 1;
                trace.record(
                    LifecycleStage::Execute,
                    StageStatus::Ok,
                    format!("Prepared verification step '{}'", step.id),
                );
                continue;
            }
            _ => unreachable!("validated by validate_executable_manifest"),
        };

        let authorized = tool_config::authorize_tool(tool_id, &summary, || {
            confirm_step_fn(step, &summary)
        })?;
        if !authorized {
            trace.record(
                LifecycleStage::Authorize,
                StageStatus::Denied,
                format!("User declined step '{}'", step.id),
            );
            let outcome = if completed_steps > 0 {
                SkillRunOutcome::PartiallySucceeded
            } else {
                SkillRunOutcome::Cancelled
            };
            return Ok(SkillExecutionReport {
                outcome,
                completed_steps,
                total_steps,
                trace,
            });
        }
        trace.record(
            LifecycleStage::Authorize,
            StageStatus::Ok,
            format!("Authorized step '{}'", step.id),
        );

        let max_attempts = (step.max_retries as usize) + 1;
        let mut last_err = None;
        let mut step_succeeded = false;
        for attempt in 1..=max_attempts {
            let result = match step.operation {
                SkillOperation::AppLaunch => {
                    let target = parse_launch_target(step)?;
                    adapter.launch(target).map(|pid| format!("Spawned {} (PID {pid})", target.display_name()))
                }
                SkillOperation::UiObserve => {
                    let target = parse_optional_launch_target(step, manifest)?;
                    desktop::observe(target)
                        .await
                        .map(|obs| format!("Observed {} node(s) in {}", obs.nodes.len(), obs.application))
                }
                SkillOperation::BrowserNavigate => {
                    let url = normalized_url
                        .as_deref()
                        .context("browser.navigate step requires a task URL")?;
                    adapter.navigate(url).map(|pid| format!("Spawned Firefox navigation (PID {pid})"))
                }
                _ => unreachable!(),
            };

            match result {
                Ok(detail) => {
                    trace.record(
                        LifecycleStage::Execute,
                        StageStatus::Ok,
                        format!("Step '{}' succeeded (attempt {attempt}): {detail}", step.id),
                    );
                    step_succeeded = true;
                    break;
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        if !step_succeeded {
            let err = last_err.expect("failed step must have an error");
            trace.record(
                LifecycleStage::Execute,
                StageStatus::Failed,
                format!("Step '{}' failed: {err:#}", step.id),
            );
            let outcome = if completed_steps > 0 {
                SkillRunOutcome::PartiallySucceeded
            } else {
                SkillRunOutcome::Failed
            };
            return Ok(SkillExecutionReport {
                outcome,
                completed_steps,
                total_steps,
                trace,
            });
        }
        completed_steps += 1;
    }

    let mut all_verified = true;
    let mut any_skipped = false;
    let mut any_url_verified = false;
    for check in &manifest.verification {
        let outcome = verification::run_check(check, normalized_url.as_deref(), &confirm_verify_fn)
            .await?;
        match outcome.status {
            CheckStatus::Verified => {
                if check.condition == VerificationCondition::UrlExactMatches {
                    any_url_verified = true;
                }
                trace.record(LifecycleStage::Verify, StageStatus::Ok, outcome.detail);
            }
            CheckStatus::Skipped => {
                any_skipped = true;
                trace.record(LifecycleStage::Verify, StageStatus::Skipped, outcome.detail);
            }
            CheckStatus::Failed => {
                all_verified = false;
                trace.record(LifecycleStage::Verify, StageStatus::Failed, outcome.detail);
            }
        }
    }

    let final_outcome = if !all_verified {
        SkillRunOutcome::UrlMismatch
    } else if any_skipped {
        SkillRunOutcome::VerificationDeclined
    } else if any_url_verified && total_steps == 1 {
        SkillRunOutcome::UrlVerified
    } else {
        SkillRunOutcome::Succeeded
    };

    trace.record(
        LifecycleStage::Report,
        StageStatus::Ok,
        format!("Skill {}@{} finished ({:?})", manifest.id, manifest.version, final_outcome),
    );

    Ok(SkillExecutionReport {
        outcome: final_outcome,
        completed_steps,
        total_steps,
        trace,
    })
}

fn parse_launch_target(step: &SkillStep) -> Result<LaunchTarget> {
    let app = step
        .parameters
        .get("application")
        .and_then(|v| v.as_str())
        .with_context(|| format!("Step '{}' requires an 'application' parameter", step.id))?;
    match app {
        "firefox" => Ok(LaunchTarget::Firefox),
        "libreoffice-writer" => Ok(LaunchTarget::Writer),
        other => bail!("Unsupported launch target '{other}' in step '{}'", step.id),
    }
}

fn parse_optional_launch_target(
    step: &SkillStep,
    manifest: &SkillManifest,
) -> Result<LaunchTarget> {
    let app = step
        .parameters
        .get("application")
        .and_then(|v| v.as_str())
        .or_else(|| manifest.applications.first().map(String::as_str))
        .with_context(|| format!("Step '{}' requires a target application", step.id))?;
    match app {
        "firefox" => Ok(LaunchTarget::Firefox),
        "libreoffice-writer" => Ok(LaunchTarget::Writer),
        other => bail!("Unsupported observe target '{other}' in step '{}'", step.id),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::validate_executable_manifest;
    use crate::skills::manifest::SkillManifest;

    #[test]
    fn accepts_multi_step_launch_and_navigate_manifest() {
        let manifest: SkillManifest = serde_json::from_value(json!({
            "format_version": 1,
            "id": "browser.launch-and-open",
            "version": "1.0.0",
            "name": "Launch and open URL",
            "description": "Launch Firefox then open a URL.",
            "platforms": ["linux"],
            "applications": ["firefox"],
            "preconditions": ["URL provided."],
            "capabilities": ["app.launch", "browser.navigate", "ui.observe"],
            "steps": [
                {
                    "id": "launch-ff",
                    "operation": "app.launch",
                    "parameters": {"application": "firefox"},
                    "max_retries": 1
                },
                {
                    "id": "open-url",
                    "operation": "browser.navigate",
                    "parameters": {"url_ref": "task.url"},
                    "max_retries": 0
                }
            ],
            "verification": [{
                "id": "url-visible",
                "condition": "url_exact_matches",
                "parameters": {"url_ref": "task.url"}
            }],
            "limitations": ["Does not submit forms."]
        }))
        .unwrap();
        assert!(validate_executable_manifest(&manifest).is_ok());
    }

    #[test]
    fn rejects_unimplemented_operations_in_executable_runner() {
        let manifest: SkillManifest = serde_json::from_value(json!({
            "format_version": 1,
            "id": "coding.edit",
            "version": "1.0.0",
            "name": "Edit workspace file",
            "description": "Write a workspace file.",
            "platforms": ["linux"],
            "applications": ["workspace"],
            "preconditions": ["Workspace open."],
            "capabilities": ["workspace.write"],
            "steps": [{
                "id": "write-file",
                "operation": "workspace.write",
                "parameters": {},
                "max_retries": 0
            }],
            "verification": [{
                "id": "file-check",
                "condition": "file_exists",
                "parameters": {"path": "/tmp/out.txt"}
            }],
            "limitations": ["Test only."]
        }))
        .unwrap();
        assert!(validate_executable_manifest(&manifest).is_err());
    }
}
