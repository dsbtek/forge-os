use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

use super::validator::RiskLevel;

const MAX_AUDIT_FILE_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditDecision {
    Allowed,
    ApprovedByUser,
    AutoApproved,
    DeniedByPolicy,
    DeniedByUser,
    RejectedValidation,
    Cancelled,
    BudgetExceeded,
}

/// Sanitized local audit record for a single agent-loop tool proposal.
/// Never stores raw task prompts, typed text, credentials, file contents, or UI text.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AuditEntry {
    pub timestamp_unix_seconds: u64,
    pub task_id: String,
    pub step: usize,
    pub primitive: String,
    pub risk_level: Option<RiskLevel>,
    pub decision: AuditDecision,
    pub outcome: String,
}

impl AuditEntry {
    pub fn now(
        task_id: impl Into<String>,
        step: usize,
        primitive: impl Into<String>,
        risk_level: Option<RiskLevel>,
        decision: AuditDecision,
        outcome: impl Into<String>,
    ) -> Self {
        let timestamp_unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            timestamp_unix_seconds,
            task_id: task_id.into(),
            step,
            primitive: primitive.into(),
            risk_level,
            decision,
            outcome: outcome.into(),
        }
    }
}

pub fn append_audit_entries(entries: &[AuditEntry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    append_audit_entries_at(&audit_log_path()?, entries)
}

fn audit_log_path() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("audit.jsonl"))
}

pub fn append_audit_entries_at(path: &Path, entries: &[AuditEntry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let dir = path
        .parent()
        .context("Audit log path has no parent directory")?;
    ensure_private_directory(dir, "audit log")?;

    let mut payload = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut payload, entry).context("Could not serialize audit entry")?;
        payload.push(b'\n');
    }

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                bail!("Audit log path must be a regular file, not a symlink or directory");
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    bail!("Audit log file has permissions broader than 0600");
                }
            }
            if meta.len().saturating_add(payload.len() as u64) > MAX_AUDIT_FILE_BYTES {
                // Rotate by replacing with the new entries rather than failing the task.
                fs::remove_file(path).context("Could not rotate oversized audit log")?;
                let mut file = create_private_file(path)?;
                file.write_all(&payload)?;
                file.sync_all()?;
                return Ok(());
            }
            let mut file = OpenOptions::new()
                .append(true)
                .open(path)
                .with_context(|| format!("Could not open audit log {}", path.display()))?;
            file.write_all(&payload)?;
            file.sync_all()?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut file = create_private_file(path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Could not inspect audit log {}", path.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{append_audit_entries_at, AuditDecision, AuditEntry};
    use crate::agent::validator::RiskLevel;

    fn test_audit_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-audit-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("audit.jsonl")
    }

    #[test]
    fn appends_private_jsonl_entries() {
        let path = test_audit_path();
        let entries = vec![AuditEntry::now(
            "task-1",
            1,
            "app.launch",
            Some(RiskLevel::Medium),
            AuditDecision::ApprovedByUser,
            "ok",
        )];
        append_audit_entries_at(&path, &entries).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"primitive\":\"app.launch\""));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = fs::metadata(&path).unwrap();
            assert_eq!(meta.permissions().mode() & 0o077, 0);
        }
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
