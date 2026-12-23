use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path},
};

use anyhow::{bail, Context, Result};

use crate::{
    desktop::{self, DesktopAdapter, LaunchTarget, PlatformDesktopAdapter},
    history::SkillRunOutcome,
    policy::tool_config::{self, ToolId},
    skills::manifest::{
        validate_workspace_relative_path, validate_workspace_write, SkillManifest, SkillOperation,
        SkillStep, VerificationCondition,
    },
    trace::{ExecutionTrace, LifecycleStage, StageStatus},
    verification::{self, CheckStatus},
};

const MAX_WORKSPACE_READ_BYTES: u64 = 64 * 1024;

#[derive(Debug)]
pub struct SkillExecutionReport {
    pub outcome: SkillRunOutcome,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub trace: ExecutionTrace,
    pub workspace_reads: Vec<WorkspaceReadOutput>,
}

#[derive(Debug)]
pub struct WorkspaceReadOutput {
    pub path: String,
    pub contents: String,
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
            SkillOperation::UiActivate => {
                let _ = parse_button_target(step)?;
            }
            SkillOperation::UiTypeText => {
                let _ = parse_text_entry_target(step)?;
            }
            SkillOperation::WorkspaceRead => {
                let _ = parse_workspace_read_path(step)?;
            }
            SkillOperation::WorkspaceWrite => {
                let _ = parse_workspace_write(step)?;
            }
            SkillOperation::BrowserNavigate => {}
            SkillOperation::TaskVerify => {}
            SkillOperation::DocumentCreate
            | SkillOperation::DocumentEdit
            | SkillOperation::WebSearch => {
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
            VerificationCondition::UrlExactMatches
            | VerificationCondition::FileExists
            | VerificationCondition::WindowTitleMatches => {}
            VerificationCondition::UrlOriginMatches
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
        format!(
            "Prepared skill {}@{} ({} step(s))",
            manifest.id,
            manifest.version,
            manifest.steps.len()
        ),
    );

    let normalized_url = match task_url {
        Some(raw) => Some(desktop::normalize_navigation_url(raw)?),
        None => None,
    };

    let adapter = PlatformDesktopAdapter;
    let total_steps = manifest.steps.len();
    let mut completed_steps = 0usize;
    let mut workspace_reads = Vec::new();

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
                workspace_reads,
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
                (ToolId::BrowserNavigate, format!("Open {url} in Firefox"))
            }
            SkillOperation::WorkspaceRead => {
                let path = parse_workspace_read_path(step)?;
                (
                    ToolId::WorkspaceRead,
                    format!(
                        "Read workspace file '{path}' (up to {MAX_WORKSPACE_READ_BYTES} bytes)"
                    ),
                )
            }
            SkillOperation::WorkspaceWrite => {
                let (path, contents) = parse_workspace_write(step)?;
                (
                    ToolId::WorkspaceWrite,
                    format!(
                        "Create new workspace file {} ({} bytes; JSON-escaped contents: {})",
                        serde_json::to_string(path)?,
                        contents.len(),
                        serde_json::to_string(contents)?
                    ),
                )
            }
            SkillOperation::UiActivate => {
                let (target, name) = parse_button_target(step)?;
                (
                    ToolId::UiActivate,
                    format!(
                        "Activate the unique visible enabled button {} in {}",
                        serde_json::to_string(name)?,
                        target.display_name()
                    ),
                )
            }
            SkillOperation::UiTypeText => {
                let (target, name, text) = parse_text_entry_target(step)?;
                (
                    ToolId::UiTypeText,
                    format!(
                        "Enter reviewed text {} into the unique empty text-entry field {} in {}",
                        serde_json::to_string(text)?,
                        serde_json::to_string(name)?,
                        target.display_name()
                    ),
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

        if matches!(
            step.operation,
            SkillOperation::UiActivate | SkillOperation::UiTypeText
        ) {
            let mut observation_step = step.clone();
            observation_step.operation = SkillOperation::UiObserve;
            let observation_summary = match step.operation {
                SkillOperation::UiActivate => {
                    let (_, name) = parse_button_target(step)?;
                    format!(
                        "Inspect accessible names and roles in the selected application to identify button {}",
                        serde_json::to_string(name)?
                    )
                }
                SkillOperation::UiTypeText => {
                    let (_, name, _) = parse_text_entry_target(step)?;
                    format!(
                        "Inspect accessible names and roles in the selected application to identify text-entry field {}",
                        serde_json::to_string(name)?
                    )
                }
                _ => unreachable!(),
            };
            let observation_authorized =
                tool_config::authorize_tool(ToolId::UiObserve, &observation_summary, || {
                    confirm_step_fn(&observation_step, &observation_summary)
                })?;
            if !observation_authorized {
                trace.record(
                    LifecycleStage::Authorize,
                    StageStatus::Denied,
                    format!(
                        "User declined accessibility inspection for step '{}'",
                        step.id
                    ),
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
                    workspace_reads,
                });
            }
        }

        let authorized =
            tool_config::authorize_tool(tool_id, &summary, || confirm_step_fn(step, &summary))?;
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
                workspace_reads,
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
        let mut step_workspace_read = None;
        for attempt in 1..=max_attempts {
            let result = match step.operation {
                SkillOperation::AppLaunch => {
                    let target = parse_launch_target(step)?;
                    adapter
                        .launch(target)
                        .map(|pid| format!("Spawned {} (PID {pid})", target.display_name()))
                }
                SkillOperation::UiObserve => {
                    let target = parse_optional_launch_target(step, manifest)?;
                    desktop::observe(target).await.map(|obs| {
                        format!(
                            "Observed {} node(s) in {}",
                            obs.nodes.len(),
                            obs.application
                        )
                    })
                }
                SkillOperation::BrowserNavigate => {
                    let url = normalized_url
                        .as_deref()
                        .context("browser.navigate step requires a task URL")?;
                    adapter
                        .navigate(url)
                        .map(|pid| format!("Spawned Firefox navigation (PID {pid})"))
                }
                SkillOperation::WorkspaceRead => {
                    let path = parse_workspace_read_path(step)?;
                    read_workspace_file(path).map(|contents| {
                        let byte_count = contents.len();
                        step_workspace_read = Some(WorkspaceReadOutput {
                            path: path.to_owned(),
                            contents,
                        });
                        format!("Read {byte_count} UTF-8 bytes from workspace file")
                    })
                }
                SkillOperation::WorkspaceWrite => {
                    let (path, contents) = parse_workspace_write(step)?;
                    create_workspace_file(path, contents).map(|()| {
                        format!(
                            "Created new workspace file {} ({} UTF-8 bytes)",
                            serde_json::to_string(path).expect("serializing a string cannot fail"),
                            contents.len()
                        )
                    })
                }
                SkillOperation::UiActivate => {
                    let (target, name) = parse_button_target(step)?;
                    desktop::activate_button(target, name).await.map(|()| {
                        format!(
                            "Activated unique enabled button {} in {}",
                            serde_json::to_string(name).expect("serializing a string cannot fail"),
                            target.display_name()
                        )
                    })
                }
                SkillOperation::UiTypeText => {
                    let (target, name, text) = parse_text_entry_target(step)?;
                    desktop::type_text(target, name, text).await.map(|()| {
                        format!(
                            "Entered and verified {} UTF-8 bytes in text-entry field {} in {}",
                            text.len(),
                            serde_json::to_string(name).expect("serializing a string cannot fail"),
                            target.display_name()
                        )
                    })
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
                workspace_reads,
            });
        }
        completed_steps += 1;
        if let Some(output) = step_workspace_read {
            workspace_reads.push(output);
        }
    }

    let mut all_verified = true;
    let mut any_skipped = false;
    let mut any_url_verified = false;
    for check in &manifest.verification {
        let outcome =
            verification::run_check(check, normalized_url.as_deref(), &confirm_verify_fn).await?;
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
        format!(
            "Skill {}@{} finished ({:?})",
            manifest.id, manifest.version, final_outcome
        ),
    );

    Ok(SkillExecutionReport {
        outcome: final_outcome,
        completed_steps,
        total_steps,
        trace,
        workspace_reads,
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

fn parse_button_target(step: &SkillStep) -> Result<(LaunchTarget, &str)> {
    if step.parameters.len() != 2 {
        bail!(
            "Step '{}' must use only 'application' and 'name' parameters",
            step.id
        );
    }
    let application = step
        .parameters
        .get("application")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires an 'application' string parameter",
                step.id
            )
        })?;
    let target = match application {
        "firefox" => LaunchTarget::Firefox,
        "libreoffice-writer" => LaunchTarget::Writer,
        other => bail!(
            "Unsupported button activation target '{other}' in step '{}'",
            step.id
        ),
    };
    let name = step
        .parameters
        .get("name")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires an exact accessible button 'name'",
                step.id
            )
        })?;
    desktop::validate_accessible_button_name(name)
        .with_context(|| format!("Step '{}' has an invalid accessible button name", step.id))?;
    Ok((target, name))
}

fn parse_text_entry_target(step: &SkillStep) -> Result<(LaunchTarget, &str, &str)> {
    if step.parameters.len() != 3 {
        bail!(
            "Step '{}' must use only 'application', 'name', and 'text' parameters",
            step.id
        );
    }
    let application = step
        .parameters
        .get("application")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires an 'application' string parameter",
                step.id
            )
        })?;
    let target = match application {
        "firefox" => LaunchTarget::Firefox,
        "libreoffice-writer" => LaunchTarget::Writer,
        other => bail!(
            "Unsupported text-entry target '{other}' in step '{}'",
            step.id
        ),
    };
    let name = step
        .parameters
        .get("name")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires an exact accessible text-entry 'name'",
                step.id
            )
        })?;
    desktop::validate_accessible_text_entry_name(name).with_context(|| {
        format!(
            "Step '{}' has an invalid accessible text-entry name",
            step.id
        )
    })?;
    let text = step
        .parameters
        .get("text")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires a reviewed 'text' string parameter",
                step.id
            )
        })?;
    desktop::validate_ui_text(text)
        .with_context(|| format!("Step '{}' has invalid text-entry contents", step.id))?;
    Ok((target, name, text))
}

fn parse_workspace_read_path(step: &SkillStep) -> Result<&str> {
    if step.parameters.len() != 1 {
        bail!("Step '{}' must use only a 'path' parameter", step.id);
    }
    let path = step
        .parameters
        .get("path")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires a relative 'path' string parameter",
                step.id
            )
        })?;
    validate_workspace_relative_path(path)
        .with_context(|| format!("Step '{}' has an invalid workspace path", step.id))?;
    Ok(path)
}

fn read_workspace_file(path: &str) -> Result<String> {
    let workspace_root =
        std::env::current_dir().context("Could not determine the active workspace")?;
    read_workspace_file_from(&workspace_root, path)
}

fn read_workspace_file_from(workspace_root: &Path, path: &str) -> Result<String> {
    validate_workspace_relative_path(path)?;
    let relative_path = Path::new(path);
    let root = workspace_root.canonicalize().with_context(|| {
        format!(
            "Could not resolve workspace root {}",
            workspace_root.display()
        )
    })?;
    let components: Vec<_> = relative_path.components().collect();
    let mut candidate = root.clone();

    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            bail!("Workspace path must contain only normal relative path components");
        };
        candidate.push(name);
        let metadata = fs::symlink_metadata(&candidate)
            .with_context(|| format!("Could not inspect workspace path '{path}'"))?;
        if metadata.file_type().is_symlink() {
            bail!("Workspace reads do not follow symbolic links");
        }
        if index + 1 < components.len() && !metadata.is_dir() {
            bail!("Workspace path contains a non-directory component");
        }
        if index + 1 == components.len() && !metadata.is_file() {
            bail!("Workspace read target must be a regular file");
        }
    }

    let canonical_path = candidate
        .canonicalize()
        .with_context(|| format!("Could not resolve workspace file '{path}'"))?;
    if !canonical_path.starts_with(&root) {
        bail!("Workspace read target resolves outside the active workspace");
    }

    let file = fs::File::open(&canonical_path)
        .with_context(|| format!("Could not open workspace file '{path}'"))?;
    if !file.metadata()?.is_file() {
        bail!("Workspace read target must be a regular file");
    }
    let mut contents = Vec::new();
    file.take(MAX_WORKSPACE_READ_BYTES + 1)
        .read_to_end(&mut contents)
        .with_context(|| format!("Could not read workspace file '{path}'"))?;
    if contents.len() as u64 > MAX_WORKSPACE_READ_BYTES {
        bail!("Workspace file exceeds the {MAX_WORKSPACE_READ_BYTES}-byte read limit");
    }
    String::from_utf8(contents).context("Workspace read target is not valid UTF-8 text")
}

fn parse_workspace_write(step: &SkillStep) -> Result<(&str, &str)> {
    if step.parameters.len() != 2 {
        bail!(
            "Step '{}' must use only 'path' and 'contents' parameters",
            step.id
        );
    }
    let path = step
        .parameters
        .get("path")
        .and_then(|value| value.as_str())
        .with_context(|| {
            format!(
                "Step '{}' requires a relative 'path' string parameter",
                step.id
            )
        })?;
    let contents = step
        .parameters
        .get("contents")
        .and_then(|value| value.as_str())
        .with_context(|| format!("Step '{}' requires a 'contents' string parameter", step.id))?;
    validate_workspace_write(path, contents)
        .with_context(|| format!("Step '{}' has invalid workspace write parameters", step.id))?;
    Ok((path, contents))
}

fn create_workspace_file(path: &str, contents: &str) -> Result<()> {
    let workspace_root =
        std::env::current_dir().context("Could not determine the active workspace")?;
    create_workspace_file_from(&workspace_root, path, contents)
}

fn create_workspace_file_from(workspace_root: &Path, path: &str, contents: &str) -> Result<()> {
    validate_workspace_write(path, contents)?;
    let root = workspace_root.canonicalize().with_context(|| {
        format!(
            "Could not resolve workspace root {}",
            workspace_root.display()
        )
    })?;
    let target = root.join(path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&target).with_context(|| {
        format!(
            "Could not create workspace file {}; existing files are never overwritten",
            serde_json::to_string(path).expect("serializing a string cannot fail")
        )
    })?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("Could not write workspace file '{}'", path))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use serde_json::json;

    use super::{read_workspace_file_from, validate_executable_manifest, MAX_WORKSPACE_READ_BYTES};
    use crate::skills::manifest::SkillManifest;

    fn temporary_workspace() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "forgeos-workspace-read-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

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

    #[test]
    fn accepts_workspace_read_with_one_relative_path_parameter() {
        let manifest: SkillManifest = serde_json::from_value(json!({
            "format_version": 1,
            "id": "workspace.read-file",
            "version": "1.0.0",
            "name": "Read workspace file",
            "description": "Read a bounded UTF-8 text file from the active workspace.",
            "platforms": ["linux"],
            "applications": [],
            "preconditions": ["The requested file is in the workspace."],
            "capabilities": ["workspace.read"],
            "steps": [{
                "id": "read-file",
                "operation": "workspace.read",
                "parameters": {"path": "src/main.rs"},
                "max_retries": 0
            }],
            "verification": [{
                "id": "file-exists",
                "condition": "file_exists",
                "parameters": {"path": "/tmp/workspace-file"}
            }],
            "limitations": ["Read-only and limited to the active workspace."]
        }))
        .unwrap();
        assert!(validate_executable_manifest(&manifest).is_ok());

        for path in [
            "",
            "/etc/passwd",
            "../outside.txt",
            "src/../outside.txt",
            "src\\main.rs",
        ] {
            let mut invalid = manifest.clone();
            invalid.steps[0]
                .parameters
                .insert("path".into(), json!(path));
            assert!(
                validate_executable_manifest(&invalid).is_err(),
                "accepted {path:?}"
            );
        }

        let mut extra_parameter = manifest;
        extra_parameter.steps[0]
            .parameters
            .insert("encoding".into(), json!("utf-8"));
        assert!(validate_executable_manifest(&extra_parameter).is_err());
    }

    #[test]
    fn accepts_ui_activate_for_a_named_button_in_an_allow_listed_application() {
        let manifest: SkillManifest = serde_json::from_value(json!({
            "format_version": 1,
            "id": "writer.activate-save",
            "version": "1.0.0",
            "name": "Activate Save button",
            "description": "Activate a uniquely named accessible button.",
            "platforms": ["linux"],
            "applications": ["libreoffice-writer"],
            "preconditions": ["The target document is open."],
            "capabilities": ["ui.activate", "ui.observe"],
            "steps": [{
                "id": "activate-save",
                "operation": "ui.activate",
                "parameters": {"application": "libreoffice-writer", "name": "Save"},
                "max_retries": 0
            }],
            "verification": [{
                "id": "document-exists",
                "condition": "file_exists",
                "parameters": {"path": "/tmp/document.odt"}
            }],
            "limitations": ["Only the exact uniquely named visible enabled button is eligible."]
        }))
        .unwrap();
        assert!(validate_executable_manifest(&manifest).is_ok());
    }

    #[test]
    fn reads_only_bounded_regular_utf8_files_inside_the_workspace() {
        let root = temporary_workspace();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        assert_eq!(
            read_workspace_file_from(&root, "src/main.rs").unwrap(),
            "fn main() {}\n"
        );

        fs::write(
            root.join("large.txt"),
            vec![b'x'; MAX_WORKSPACE_READ_BYTES as usize + 1],
        )
        .unwrap();
        assert!(read_workspace_file_from(&root, "large.txt").is_err());
        fs::write(root.join("binary.txt"), [0xff, 0xfe]).unwrap();
        assert!(read_workspace_file_from(&root, "binary.txt").is_err());
        assert!(read_workspace_file_from(&root, "src").is_err());

        #[cfg(unix)]
        {
            let outside = temporary_workspace();
            fs::write(outside.join("private.txt"), "not in the workspace").unwrap();
            std::os::unix::fs::symlink(root.join("src/main.rs"), root.join("linked.rs")).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("linked-dir")).unwrap();
            assert!(read_workspace_file_from(&root, "linked.rs").is_err());
            assert!(read_workspace_file_from(&root, "linked-dir/private.txt").is_err());
            fs::remove_dir_all(outside).unwrap();
        }

        fs::remove_dir_all(root).unwrap();
    }
}
