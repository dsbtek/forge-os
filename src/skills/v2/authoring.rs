use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

use crate::{
    agent::{
        audit::AuditDecision,
        state::{AgentReport, TaskState},
        validator::RiskLevel,
    },
    storage::{create_private_file, data_home_directory, ensure_private_directory},
};

use super::format::{load_skill_package, parse_skill_markdown, SkillV2Package};

pub fn default_drafts_dir() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("skill-drafts-v2"))
}

pub fn default_user_skills_dir() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("skills-v2"))
}

/// Generate a reviewable, non-active `SKILL.md` draft from a verified `AgentReport`.
/// Never auto-activates the draft; saves it under `skill-drafts-v2/<skill_name>/SKILL.md`.
pub fn draft_skill_from_report(
    report: &AgentReport,
    skill_name: &str,
    description: &str,
    created_date: &str,
) -> Result<String> {
    if report.final_state != TaskState::Verified {
        bail!(
            "Refusing to draft a skill from an unverified run (final_state={}); only verified runs may produce skill drafts",
            report.final_state.as_str()
        );
    }

    let mut capabilities = BTreeSet::new();
    let mut highest_risk = RiskLevel::Low;
    let mut procedure_steps = Vec::new();

    for entry in &report.audit_entries {
        if matches!(
            entry.decision,
            AuditDecision::ApprovedByUser | AuditDecision::AutoApproved
        ) && entry.primitive != "task.complete"
            && entry.primitive != "task.ask_user"
            && entry.primitive != "runtime.loop"
        {
            capabilities.insert(entry.primitive.clone());
            if let Some(r) = entry.risk_level {
                highest_risk = match (highest_risk, r) {
                    (_, RiskLevel::High) | (RiskLevel::High, _) => RiskLevel::High,
                    (_, RiskLevel::Medium) | (RiskLevel::Medium, _) => RiskLevel::Medium,
                    _ => RiskLevel::Low,
                };
            }
            procedure_steps.push(format!(
                "{}. Execute `{}` (verified outcome: `{}`).",
                procedure_steps.len() + 1,
                entry.primitive,
                entry.outcome
            ));
        }
    }

    if capabilities.is_empty() {
        capabilities.insert("ui.observe".to_owned());
        procedure_steps.push("1. Inspect the target application state before acting.".to_owned());
    }

    let cap_list: Vec<String> = capabilities.into_iter().collect();
    let risk_str = match highest_risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
    };

    let mut criteria_lines = Vec::new();
    for ev in &report.verification_evidence {
        if ev.passed {
            criteria_lines.push(format!("- `{}`: {}", ev.check, ev.detail));
        }
    }
    if criteria_lines.is_empty() {
        criteria_lines.push("- Independent runtime verifier confirms the expected state.".to_owned());
    }

    let markdown = [
        "---".to_owned(),
        "format_version: 2".to_owned(),
        format!("name: {skill_name}"),
        "version: 0.1.0".to_owned(),
        format!("description: {description}"),
        "platforms: [linux]".to_owned(),
        format!("capabilities: [{}]", cap_list.join(", ")),
        format!("risk_level: {risk_str}"),
        "provenance:".to_owned(),
        "  author: local-draft".to_owned(),
        "  source: draft".to_owned(),
        format!("  created: \"{created_date}\""),
        "---".to_owned(),
        String::new(),
        "## When to use".to_owned(),
        format!(
            "Drafted from verified task `{}` ({} step(s)). Review and edit before promoting.",
            report.task_id, report.steps_executed
        ),
        String::new(),
        "## Procedure".to_owned(),
        procedure_steps.join("\n"),
        String::new(),
        "## Tips and pitfalls".to_owned(),
        "- Review declared capabilities and stop-and-ask if the UI diverges.".to_owned(),
        String::new(),
        "## Success criteria".to_owned(),
        criteria_lines.join("\n"),
        String::new(),
    ]
    .join("\n");

    // Validate the generated SKILL.md against the strict v2 parser before returning.
    parse_skill_markdown(&markdown).context("Generated skill draft failed v2 validation")?;
    Ok(markdown)
}

pub fn save_skill_draft_at(drafts_root: &Path, skill_name: &str, markdown: &str) -> Result<PathBuf> {
    parse_skill_markdown(markdown)?;
    let pkg_dir = drafts_root.join(skill_name);
    ensure_private_directory(&pkg_dir, "skill draft")?;
    let md_path = pkg_dir.join("SKILL.md");
    if md_path.exists() {
        fs::remove_file(&md_path)?;
    }
    let mut file = create_private_file(&md_path)?;
    file.write_all(markdown.as_bytes())?;
    file.sync_all()?;
    Ok(pkg_dir)
}

pub fn list_skill_drafts_at(drafts_root: &Path) -> Result<Vec<SkillV2Package>> {
    if !drafts_root.is_dir() {
        return Ok(Vec::new());
    }
    let mut drafts = Vec::new();
    for entry in fs::read_dir(drafts_root)? {
        let path = entry?.path();
        if path.is_dir() && path.join("SKILL.md").exists() {
            if let Ok(pkg) = load_skill_package(&path) {
                drafts.push(pkg);
            }
        }
    }
    drafts.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    Ok(drafts)
}

/// Promote a reviewed draft from `drafts_root/<name>` into `active_root/<name>`,
/// archiving any existing active version into `active_root/.archive/<name>-<version>/` for rollback.
pub fn promote_skill_draft_at(
    drafts_root: &Path,
    active_root: &Path,
    skill_name: &str,
) -> Result<SkillV2Package> {
    let draft_dir = drafts_root.join(skill_name);
    let _draft_pkg = load_skill_package(&draft_dir)
        .with_context(|| format!("Draft skill '{skill_name}' is missing or invalid"))?;

    ensure_private_directory(active_root, "active skills-v2")?;
    let target_dir = active_root.join(skill_name);
    if target_dir.exists() {
        if let Ok(existing) = load_skill_package(&target_dir) {
            let archive_dir = active_root
                .join(".archive")
                .join(format!("{}-{}", existing.metadata.name, existing.metadata.version));
            ensure_private_directory(&archive_dir, "archived skill version")?;
            let _ = fs::copy(target_dir.join("SKILL.md"), archive_dir.join("SKILL.md"));
        }
        fs::remove_dir_all(&target_dir)?;
    }
    ensure_private_directory(&target_dir, "promoted skill")?;
    fs::copy(draft_dir.join("SKILL.md"), target_dir.join("SKILL.md"))?;
    load_skill_package(&target_dir)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use crate::{
        agent::{
            audit::{AuditDecision, AuditEntry},
            state::{AgentReport, TaskState},
            validator::RiskLevel,
            verifier::VerificationCheckEvidence,
        },
        trace::ExecutionTrace,
    };

    use super::{
        draft_skill_from_report, list_skill_drafts_at, promote_skill_draft_at, save_skill_draft_at,
    };

    fn temp_dirs() -> (PathBuf, PathBuf, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "forgeos-draft-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        (root.clone(), root.join("drafts"), root.join("active"))
    }

    fn sample_report(state: TaskState) -> AgentReport {
        AgentReport {
            task_id: "task-42".to_owned(),
            provider_id: "local:test".to_owned(),
            final_state: state,
            state_history: vec![TaskState::Planning, state],
            summary: "Opened Firefox".to_owned(),
            reason: None,
            pending_question: None,
            steps_executed: 2,
            replan_count: 0,
            compactions_triggered: 0,
            tokens_used: 120,
            elapsed_ms: 400,
            last_gateway_meta: None,
            selected_skills: vec![],
            verification_evidence: vec![VerificationCheckEvidence {
                check: "active_window_ready".to_owned(),
                passed: true,
                detail: "Firefox window verified".to_owned(),
            }],
            trace: ExecutionTrace::new(),
            audit_entries: vec![AuditEntry::now(
                "task-42",
                1,
                "app.launch",
                Some(RiskLevel::Medium),
                AuditDecision::ApprovedByUser,
                "executed_verified",
            )],
        }
    }

    #[test]
    fn drafts_from_verified_run_refuses_unverified_and_promotes_cleanly() {
        assert!(draft_skill_from_report(
            &sample_report(TaskState::Partial),
            "open-firefox-draft",
            "Open Firefox and check active window.",
            "2026-12-24"
        )
        .is_err());

        let md = draft_skill_from_report(
            &sample_report(TaskState::Verified),
            "open-firefox-draft",
            "Open Firefox and check active window.",
            "2026-12-24",
        )
        .unwrap();

        let (root, drafts, active) = temp_dirs();
        save_skill_draft_at(&drafts, "open-firefox-draft", &md).unwrap();
        let listed = list_skill_drafts_at(&drafts).unwrap();
        assert_eq!(listed.len(), 1);

        let promoted = promote_skill_draft_at(&drafts, &active, "open-firefox-draft").unwrap();
        assert_eq!(promoted.metadata.name, "open-firefox-draft");
        assert_eq!(promoted.metadata.capabilities, vec!["app.launch"]);
        let _ = fs::remove_dir_all(root);
    }
}
