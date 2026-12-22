use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

const HISTORY_FORMAT_VERSION: u32 = 1;
const MAX_HISTORY_ENTRIES: usize = 100;
const MAX_HISTORY_FILE_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillRunOutcome {
    Cancelled,
    Succeeded,
    PartiallySucceeded,
    NavigationSpawned,
    UrlVerified,
    UrlMismatch,
    AddressBarNotFound,
    VerificationDeclined,
    Failed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    SkillRun,
    DirectNavigation,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub timestamp_unix_seconds: u64,
    pub source: HistorySource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_version: Option<String>,
    pub outcome: SkillRunOutcome,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HistoryStore {
    format_version: u32,
    enabled: bool,
    #[serde(default)]
    retention_days: Option<u32>,
    entries: Vec<HistoryEntry>,
}

impl Default for HistoryStore {
    fn default() -> Self {
        Self {
            format_version: HISTORY_FORMAT_VERSION,
            enabled: false,
            retention_days: None,
            entries: Vec::new(),
        }
    }
}

pub fn status() -> Result<(bool, usize, Option<u32>)> {
    status_at(&history_path()?)
}

fn status_at(path: &Path) -> Result<(bool, usize, Option<u32>)> {
    let mut store = load_store(path)?;
    prune_expired(&mut store, current_timestamp()?);
    Ok((store.enabled, store.entries.len(), store.retention_days))
}

pub fn entries() -> Result<Vec<HistoryEntry>> {
    entries_at(&history_path()?)
}

fn entries_at(path: &Path) -> Result<Vec<HistoryEntry>> {
    let mut store = load_store(path)?;
    prune_expired(&mut store, current_timestamp()?);
    Ok(store.entries)
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    let path = history_path()?;
    set_enabled_at(&path, enabled)
}

fn set_enabled_at(path: &Path, enabled: bool) -> Result<()> {
    let mut store = load_store(path)?;
    store.enabled = enabled;
    save_store(path, &store)
}

pub fn set_retention_days(days: Option<u32>) -> Result<()> {
    let path = history_path()?;
    set_retention_days_at(&path, days)
}

fn set_retention_days_at(path: &Path, days: Option<u32>) -> Result<()> {
    if days == Some(0) {
        bail!("Retention days must be at least 1, or 'none' to disable age pruning");
    }
    let mut store = load_store(path)?;
    store.retention_days = days;
    prune_expired(&mut store, current_timestamp()?);
    save_store(path, &store)
}

fn prune_expired(store: &mut HistoryStore, now_unix_seconds: u64) {
    if let Some(days) = store.retention_days {
        let cutoff = now_unix_seconds.saturating_sub(u64::from(days) * 86_400);
        store
            .entries
            .retain(|entry| entry.timestamp_unix_seconds >= cutoff);
    }
}

pub fn clear() -> Result<usize> {
    let path = history_path()?;
    clear_at(&path)
}

fn clear_at(path: &Path) -> Result<usize> {
    let mut store = load_store(path)?;
    let removed = store.entries.len();
    store.entries.clear();
    save_store(path, &store)?;
    Ok(removed)
}

pub fn record_skill_run(
    skill_id: &str,
    skill_version: &str,
    outcome: SkillRunOutcome,
) -> Result<()> {
    let path = history_path()?;
    record_entry_at(
        &path,
        HistoryEntry {
            timestamp_unix_seconds: current_timestamp()?,
            source: HistorySource::SkillRun,
            skill_id: Some(skill_id.to_owned()),
            skill_version: Some(skill_version.to_owned()),
            outcome,
        },
    )
}

pub fn record_direct_navigation(outcome: SkillRunOutcome) -> Result<()> {
    let path = history_path()?;
    record_entry_at(
        &path,
        HistoryEntry {
            timestamp_unix_seconds: current_timestamp()?,
            source: HistorySource::DirectNavigation,
            skill_id: None,
            skill_version: None,
            outcome,
        },
    )
}

#[cfg(test)]
fn record_skill_run_at(
    path: &Path,
    skill_id: &str,
    skill_version: &str,
    outcome: SkillRunOutcome,
) -> Result<()> {
    let timestamp_unix_seconds = current_timestamp()?;
    record_entry_at(
        path,
        HistoryEntry {
            timestamp_unix_seconds,
            source: HistorySource::SkillRun,
            skill_id: Some(skill_id.to_owned()),
            skill_version: Some(skill_version.to_owned()),
            outcome,
        },
    )
}

fn record_entry_at(path: &Path, entry: HistoryEntry) -> Result<()> {
    let mut store = load_store(path)?;
    if !store.enabled {
        return Ok(());
    }
    store.entries.push(entry);
    prune_expired(&mut store, current_timestamp()?);
    if store.entries.len() > MAX_HISTORY_ENTRIES {
        let excess = store.entries.len() - MAX_HISTORY_ENTRIES;
        store.entries.drain(..excess);
    }
    save_store(path, &store)
}

fn current_timestamp() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("System clock is before the Unix epoch")?
        .as_secs())
}

fn history_path() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("execution-history.json"))
}

fn load_store(path: &Path) -> Result<HistoryStore> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HistoryStore::default())
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Could not inspect history file {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("History path must be a regular file, not a symlink or directory");
    }
    if metadata.len() > MAX_HISTORY_FILE_BYTES as u64 {
        bail!("History file exceeds the {MAX_HISTORY_FILE_BYTES}-byte limit");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("History file has permissions broader than 0600");
        }
    }

    let contents = fs::read(path)
        .with_context(|| format!("Could not read history file {}", path.display()))?;
    if contents.len() > MAX_HISTORY_FILE_BYTES {
        bail!("History file exceeds the {MAX_HISTORY_FILE_BYTES}-byte limit");
    }
    let store: HistoryStore = serde_json::from_slice(&contents)
        .context("History file is not valid ForgeOS history JSON")?;
    if store.format_version != HISTORY_FORMAT_VERSION {
        bail!(
            "Unsupported history format version {}",
            store.format_version
        );
    }
    if store.entries.len() > MAX_HISTORY_ENTRIES {
        bail!("History file exceeds the {MAX_HISTORY_ENTRIES}-entry limit");
    }
    if store.entries.iter().any(|entry| match entry.source {
        HistorySource::SkillRun => entry.skill_id.is_none() || entry.skill_version.is_none(),
        HistorySource::DirectNavigation => {
            entry.skill_id.is_some() || entry.skill_version.is_some()
        }
    }) {
        bail!("History entries contain fields inconsistent with their source");
    }
    Ok(store)
}

fn save_store(path: &Path, store: &HistoryStore) -> Result<()> {
    let directory = path
        .parent()
        .context("History file path has no parent directory")?;
    ensure_private_directory(directory, "history")?;
    let contents = serde_json::to_vec(store).context("Could not serialize history")?;
    if contents.len() > MAX_HISTORY_FILE_BYTES {
        bail!("History file would exceed the {MAX_HISTORY_FILE_BYTES}-byte limit");
    }

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let (temporary_path, mut file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temp_path = directory.join(format!(
                ".execution-history-{}-{id}.tmp",
                std::process::id()
            ));
            match create_private_file(&temp_path) {
                Ok(file) => Some(Ok((temp_path, file))),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .context("Could not allocate a temporary history file")??;

    let write_result = file.write_all(&contents).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let cleanup = fs::remove_file(&temporary_path);
        return match cleanup {
            Ok(()) => Err(error).context("Could not write temporary history file"),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not write temporary history file; cleanup also failed: {cleanup_error}"
            )),
        };
    }
    if let Err(error) = fs::rename(&temporary_path, path) {
        let cleanup = fs::remove_file(&temporary_path);
        return match cleanup {
            Ok(()) => Err(error).with_context(|| {
                format!(
                    "Could not atomically update history file {}",
                    path.display()
                )
            }),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not update history file {}; temporary-file cleanup also failed: {cleanup_error}",
                path.display()
            )),
        };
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

    use super::{
        clear_at, entries_at, record_entry_at, record_skill_run_at, set_enabled_at,
        set_retention_days_at, status_at, HistoryEntry, HistorySource, SkillRunOutcome,
        MAX_HISTORY_ENTRIES,
    };

    fn test_history_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-history-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("execution-history.json")
    }

    #[test]
    fn history_is_opt_in_and_clear_preserves_the_setting() {
        let path = test_history_path();
        assert_eq!(status_at(&path).unwrap(), (false, 0, None));
        record_skill_run_at(
            &path,
            "browser.open-url",
            "1.0.0",
            SkillRunOutcome::UrlVerified,
        )
        .unwrap();
        assert!(entries_at(&path).unwrap().is_empty());

        set_enabled_at(&path, true).unwrap();
        record_skill_run_at(
            &path,
            "browser.open-url",
            "1.0.0",
            SkillRunOutcome::UrlVerified,
        )
        .unwrap();
        assert_eq!(status_at(&path).unwrap(), (true, 1, None));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = fs::metadata(&path).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o077, 0);
        }
        assert_eq!(clear_at(&path).unwrap(), 1);
        assert_eq!(status_at(&path).unwrap(), (true, 0, None));

        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn direct_navigation_history_contains_no_url_or_skill_fields() {
        let path = test_history_path();
        set_enabled_at(&path, true).unwrap();
        record_entry_at(
            &path,
            HistoryEntry {
                timestamp_unix_seconds: 1,
                source: HistorySource::DirectNavigation,
                skill_id: None,
                skill_version: None,
                outcome: SkillRunOutcome::UrlVerified,
            },
        )
        .unwrap();

        let entries = entries_at(&path).unwrap();
        assert_eq!(entries[0].source, HistorySource::DirectNavigation);
        assert_eq!(entries[0].skill_id, None);
        assert_eq!(entries[0].skill_version, None);
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn history_retains_only_the_most_recent_bounded_entries() {
        let path = test_history_path();
        set_enabled_at(&path, true).unwrap();
        for index in 0..(MAX_HISTORY_ENTRIES + 3) {
            record_skill_run_at(
                &path,
                "browser.open-url",
                &format!("1.0.{index}"),
                SkillRunOutcome::Cancelled,
            )
            .unwrap();
        }

        let entries = entries_at(&path).unwrap();
        assert_eq!(entries.len(), MAX_HISTORY_ENTRIES);
        assert_eq!(entries[0].skill_version.as_deref(), Some("1.0.3"));
        assert_eq!(
            entries.last().unwrap().skill_version.as_deref(),
            Some(format!("1.0.{}", MAX_HISTORY_ENTRIES + 2).as_str())
        );
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn history_entry_schema_does_not_accept_task_or_url_fields() {
        let entry = serde_json::from_value::<HistoryEntry>(serde_json::json!({
            "timestamp_unix_seconds": 1,
            "source": "skill_run",
            "skill_id": "browser.open-url",
            "skill_version": "1.0.0",
            "outcome": "url_verified",
            "url": "https://example.com"
        }));
        assert!(entry.is_err());
    }

    #[test]
    fn retention_days_prunes_expired_entries() {
        let path = test_history_path();
        set_enabled_at(&path, true).unwrap();
        record_entry_at(
            &path,
            HistoryEntry {
                timestamp_unix_seconds: 1,
                source: HistorySource::DirectNavigation,
                skill_id: None,
                skill_version: None,
                outcome: SkillRunOutcome::UrlVerified,
            },
        )
        .unwrap();
        assert_eq!(entries_at(&path).unwrap().len(), 1);
        assert!(set_retention_days_at(&path, Some(0)).is_err());
        set_retention_days_at(&path, Some(7)).unwrap();
        assert!(entries_at(&path).unwrap().is_empty());
        assert_eq!(status_at(&path).unwrap(), (true, 0, Some(7)));
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
