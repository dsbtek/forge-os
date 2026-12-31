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

use super::format::{capability_min_risk, load_skill_package, parse_skill_markdown, SkillV2Package};

#[derive(Clone, Debug)]
pub struct ResearchSkillSpec {
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub when_to_use: String,
    pub procedure: Vec<String>,
    pub tips_and_pitfalls: Vec<String>,
    pub success_criteria: Vec<String>,
    pub source_urls: Vec<String>,
}

/// Generate a validated v2 `SKILL.md` draft from web research or agent-discovered procedure.
/// Automatically raises `risk_level` to satisfy the capability risk floor (`Decision D8`).
pub fn draft_skill_from_research(spec: &ResearchSkillSpec, created_date: &str) -> Result<String> {
    let caps: Vec<String> = if spec.capabilities.is_empty() {
        vec!["shell.run".to_owned()]
    } else {
        spec.capabilities.clone()
    };
    let mut highest_risk = RiskLevel::Low;
    for cap in &caps {
        let r = capability_min_risk(cap);
        highest_risk = match (highest_risk, r) {
            (RiskLevel::High, _) | (_, RiskLevel::High) => RiskLevel::High,
            (RiskLevel::Medium, _) | (_, RiskLevel::Medium) => RiskLevel::Medium,
            _ => RiskLevel::Low,
        };
    }
    let risk_str = match highest_risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
    };

    let proc_lines: Vec<String> = if spec.procedure.is_empty() {
        vec!["1. Follow the researched steps carefully and ask for approval before acting.".to_owned()]
    } else {
        spec.procedure
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s.trim()))
            .collect()
    };

    let mut tip_lines: Vec<String> = spec
        .tips_and_pitfalls
        .iter()
        .map(|t| format!("- {}", t.trim()))
        .collect();
    for url in &spec.source_urls {
        let cleaned = url.trim();
        if !cleaned.is_empty() {
            tip_lines.push(format!("- Researched reference: {cleaned}"));
        }
    }
    if tip_lines.is_empty() {
        tip_lines.push("- Review all commands and confirm before executing high-risk actions.".to_owned());
    }

    let criteria_lines: Vec<String> = if spec.success_criteria.is_empty() {
        vec!["- Independent verification confirms the requested task outcome.".to_owned()]
    } else {
        spec.success_criteria
            .iter()
            .map(|c| format!("- {}", c.trim()))
            .collect()
    };

    let markdown = [
        "---".to_owned(),
        "format_version: 2".to_owned(),
        format!("name: {}", spec.name.trim()),
        "version: 0.1.0".to_owned(),
        format!("description: {}", spec.description.trim().replace('\n', " ")),
        "platforms: [linux]".to_owned(),
        format!("capabilities: [{}]", caps.join(", ")),
        format!("risk_level: {risk_str}"),
        "provenance:".to_owned(),
        "  author: web-research-draft".to_owned(),
        "  source: draft".to_owned(),
        format!("  created: \"{created_date}\""),
        "---".to_owned(),
        String::new(),
        "## When to use".to_owned(),
        spec.when_to_use.trim().to_owned(),
        String::new(),
        "## Procedure".to_owned(),
        proc_lines.join("\n"),
        String::new(),
        "## Tips and pitfalls".to_owned(),
        tip_lines.join("\n"),
        String::new(),
        "## Success criteria".to_owned(),
        criteria_lines.join("\n"),
        String::new(),
    ]
    .join("\n");

    let _ = parse_skill_markdown(&markdown)
        .context("Generated research skill draft failed Skill v2 validation")?;
    Ok(markdown)
}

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

pub fn save_skill_draft(skill_name: &str, markdown: &str) -> Result<PathBuf> {
    save_skill_draft_at(&default_drafts_dir()?, skill_name, markdown)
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
            subtasks: vec![],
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

    #[test]
    fn drafts_research_skill_enforces_risk_floor_and_promotes_for_reuse() {
        let spec = super::ResearchSkillSpec {
            name: "check-disk-usage".to_owned(),
            description: "Inspect disk usage on Linux using df and du.".to_owned(),
            capabilities: vec!["shell.run".to_owned()],
            when_to_use: "When the user asks how much disk space is used or free.".to_owned(),
            procedure: vec!["Run `df -h` with user approval.".to_owned()],
            tips_and_pitfalls: vec!["Do not delete files without explicit approval.".to_owned()],
            success_criteria: vec!["Command exits with code 0 and reports filesystem usage.".to_owned()],
            source_urls: vec!["https://man7.org/linux/man-pages/man1/df.1.html".to_owned()],
        };
        let md = super::draft_skill_from_research(&spec, "2026-12-28").unwrap();
        assert!(md.contains("risk_level: high"));

        let (root, drafts, active) = temp_dirs();
        save_skill_draft_at(&drafts, "check-disk-usage", &md).unwrap();
        let promoted = promote_skill_draft_at(&drafts, &active, "check-disk-usage").unwrap();
        assert_eq!(promoted.metadata.name, "check-disk-usage");
        assert_eq!(promoted.metadata.risk_level, RiskLevel::High);
        let _ = fs::remove_dir_all(root);
    }
}
