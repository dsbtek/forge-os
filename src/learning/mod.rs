pub mod signed_skill;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

const LEARNING_FORMAT_VERSION: u32 = 1;
const EXPERIENCE_SCHEMA_VERSION: u32 = 1;
const MAX_LEARNING_FILE_BYTES: usize = 256 * 1024;
const MAX_QUEUED_RECORDS: usize = 200;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContributionConfig {
    pub format_version: u32,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl Default for ContributionConfig {
    fn default() -> Self {
        Self {
            format_version: LEARNING_FORMAT_VERSION,
            enabled: false,
            endpoint: None,
        }
    }
}

/// Schema-minimized execution experience record (TDD §10.3).
/// Structurally excludes raw prompts, file contents, credentials, screenshots, and UI text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExperienceRecord {
    pub schema_version: u32,
    pub event_id: String,
    pub skill_id: String,
    pub skill_version: String,
    pub os_family: String,
    pub application_family: String,
    pub outcome: String,
    pub verification_method: String,
    pub duration_ms: u64,
    pub replan_count: usize,
}

impl ExperienceRecord {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != EXPERIENCE_SCHEMA_VERSION {
            bail!("Unsupported experience record schema_version {}", self.schema_version);
        }
        if self.event_id.is_empty() || self.event_id.len() > 64 {
            bail!("Invalid event_id length");
        }
        if self.skill_id.is_empty() || self.skill_id.len() > 64 {
            bail!("Invalid skill_id length");
        }
        if !matches!(
            self.outcome.as_str(),
            "verified" | "partial" | "failed" | "cancelled"
        ) {
            bail!("Invalid outcome '{}'", self.outcome);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct QueueFile {
    format_version: u32,
    records: Vec<ExperienceRecord>,
}

pub fn default_config_path() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("learning-config.json"))
}

pub fn default_queue_path() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("contribution-queue.json"))
}

pub fn status() -> Result<ContributionConfig> {
    load_config(&default_config_path()?)
}

pub fn set_enabled(enabled: bool) -> Result<ContributionConfig> {
    set_enabled_at(&default_config_path()?, enabled)
}

pub fn set_enabled_at(path: &Path, enabled: bool) -> Result<ContributionConfig> {
    let mut cfg = load_config(path)?;
    cfg.enabled = enabled;
    save_json_private(path, &cfg, "learning config")?;
    Ok(cfg)
}

pub fn preview_queue() -> Result<Vec<ExperienceRecord>> {
    preview_queue_at(&default_queue_path()?)
}

pub fn preview_queue_at(path: &Path) -> Result<Vec<ExperienceRecord>> {
    Ok(load_queue(path)?.records)
}

pub fn enqueue_record(record: ExperienceRecord) -> Result<bool> {
    enqueue_record_at(&default_config_path()?, &default_queue_path()?, record)
}

pub fn enqueue_record_at(
    cfg_path: &Path,
    queue_path: &Path,
    record: ExperienceRecord,
) -> Result<bool> {
    let cfg = load_config(cfg_path)?;
    if !cfg.enabled {
        return Ok(false);
    }
    record.validate()?;
    let mut q = load_queue(queue_path)?;
    q.format_version = LEARNING_FORMAT_VERSION;
    q.records.push(record);
    if q.records.len() > MAX_QUEUED_RECORDS {
        let excess = q.records.len() - MAX_QUEUED_RECORDS;
        q.records.drain(0..excess);
    }
    save_json_private(queue_path, &q, "contribution queue")?;
    Ok(true)
}

pub fn clear_queue() -> Result<usize> {
    clear_queue_at(&default_queue_path()?)
}

pub fn clear_queue_at(path: &Path) -> Result<usize> {
    let q = load_queue(path)?;
    let count = q.records.len();
    let empty = QueueFile {
        format_version: LEARNING_FORMAT_VERSION,
        records: Vec::new(),
    };
    save_json_private(path, &empty, "contribution queue")?;
    Ok(count)
}

fn load_config(path: &Path) -> Result<ContributionConfig> {
    match load_json_private::<ContributionConfig>(path, "learning config")? {
        Some(cfg) => {
            if cfg.format_version != LEARNING_FORMAT_VERSION {
                bail!("Unsupported learning config version {}", cfg.format_version);
            }
            Ok(cfg)
        }
        None => Ok(ContributionConfig::default()),
    }
}

fn load_queue(path: &Path) -> Result<QueueFile> {
    match load_json_private::<QueueFile>(path, "contribution queue")? {
        Some(q) => Ok(q),
        None => Ok(QueueFile {
            format_version: LEARNING_FORMAT_VERSION,
            records: Vec::new(),
        }),
    }
}

fn load_json_private<T: for<'de> Deserialize<'de>>(path: &Path, label: &str) -> Result<Option<T>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("Could not inspect {label}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("{label} path must be a regular file, not a symlink");
    }
    if meta.len() > MAX_LEARNING_FILE_BYTES as u64 {
        bail!("{label} exceeds {MAX_LEARNING_FILE_BYTES}-byte limit");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            bail!("{label} has permissions broader than 0600");
        }
    }
    let raw = fs::read(path).with_context(|| format!("Could not read {label}"))?;
    let parsed = serde_json::from_slice(&raw).with_context(|| format!("Invalid {label} JSON"))?;
    Ok(Some(parsed))
}

fn save_json_private<T: Serialize>(path: &Path, value: &T, label: &str) -> Result<()> {
    let dir = path
        .parent()
        .with_context(|| format!("{label} path has no parent directory"))?;
    ensure_private_directory(dir, label)?;
    let bytes = serde_json::to_vec_pretty(value)?;
    if bytes.len() > MAX_LEARNING_FILE_BYTES {
        bail!("{label} would exceed {MAX_LEARNING_FILE_BYTES}-byte limit");
    }
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let (tmp_path, mut file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
            let p = dir.join(format!(".learning-{}-{id}.tmp", std::process::id()));
            match create_private_file(&p) {
                Ok(f) => Some(Ok((p, f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .context("Could not allocate temporary file")??;
    let res = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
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
        clear_queue_at, enqueue_record_at, preview_queue_at, set_enabled_at, ExperienceRecord,
    };

    fn temp_paths() -> (PathBuf, PathBuf, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-learn-test-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let dir = root.join("forgeos");
        (root, dir.join("cfg.json"), dir.join("queue.json"))
    }

    fn sample_record() -> ExperienceRecord {
        ExperienceRecord {
            schema_version: 1,
            event_id: "evt-1".to_owned(),
            skill_id: "firefox-basics".to_owned(),
            skill_version: "1.0.0".to_owned(),
            os_family: "linux".to_owned(),
            application_family: "browser".to_owned(),
            outcome: "verified".to_owned(),
            verification_method: "url_exact_matches".to_owned(),
            duration_ms: 1400,
            replan_count: 0,
        }
    }

    #[test]
    fn contribution_is_off_by_default_and_queue_can_be_previewed_and_cleared() {
        let (root, cfg, queue) = temp_paths();
        // Disabled by default -> refuses to enqueue
        assert!(!enqueue_record_at(&cfg, &queue, sample_record()).unwrap());
        assert!(preview_queue_at(&queue).unwrap().is_empty());

        // Enable -> enqueues, previews, and clears cleanly
        set_enabled_at(&cfg, true).unwrap();
        assert!(enqueue_record_at(&cfg, &queue, sample_record()).unwrap());
        assert_eq!(preview_queue_at(&queue).unwrap().len(), 1);
        assert_eq!(clear_queue_at(&queue).unwrap(), 1);
        assert!(preview_queue_at(&queue).unwrap().is_empty());

        let _ = fs::remove_dir_all(root);
    }
}
