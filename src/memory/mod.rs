use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

const MEMORY_FORMAT_VERSION: u32 = 1;
const MAX_MEMORY_FILE_BYTES: usize = 512 * 1024;
const MAX_MEMORY_RECORDS: usize = 500;
const MAX_CONTENT_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Episodic,
    Semantic,
    LearningEvidence,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::LearningEvidence => "learning_evidence",
        }
    }
}

/// Local memory record (untrusted data, never an authority source).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryRecord {
    pub id: String,
    pub kind: MemoryKind,
    pub scope: String,
    pub provenance: String,
    pub created_unix_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MemoryStoreFile {
    format_version: u32,
    next_seq: u64,
    records: Vec<MemoryRecord>,
}

impl Default for MemoryStoreFile {
    fn default() -> Self {
        Self {
            format_version: MEMORY_FORMAT_VERSION,
            next_seq: 1,
            records: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MemoryStats {
    pub total: usize,
    pub episodic: usize,
    pub semantic: usize,
    pub learning_evidence: usize,
}

pub fn default_memory_path() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("memory.json"))
}

pub fn add_record(
    kind: MemoryKind,
    scope: &str,
    provenance: &str,
    content: &str,
    retention_days: Option<u32>,
    evidence_ref: Option<String>,
) -> Result<MemoryRecord> {
    add_record_at(
        &default_memory_path()?,
        kind,
        scope,
        provenance,
        content,
        retention_days,
        evidence_ref,
    )
}

pub fn add_record_at(
    path: &Path,
    kind: MemoryKind,
    scope: &str,
    provenance: &str,
    content: &str,
    retention_days: Option<u32>,
    evidence_ref: Option<String>,
) -> Result<MemoryRecord> {
    validate_record_fields(scope, provenance, content)?;
    let mut store = load_store(path)?;
    prune_expired(&mut store, now_unix_seconds());

    let seq = store.next_seq;
    store.next_seq = store.next_seq.saturating_add(1);
    let record = MemoryRecord {
        id: format!("mem-{seq}"),
        kind,
        scope: scope.trim().to_owned(),
        provenance: provenance.trim().to_owned(),
        created_unix_seconds: now_unix_seconds(),
        retention_days,
        content: content.trim().to_owned(),
        evidence_ref,
    };
    store.records.push(record.clone());
    if store.records.len() > MAX_MEMORY_RECORDS {
        let excess = store.records.len() - MAX_MEMORY_RECORDS;
        store.records.drain(0..excess);
    }
    save_store(path, &store)?;
    Ok(record)
}

pub fn list_records(kind: Option<MemoryKind>) -> Result<Vec<MemoryRecord>> {
    list_records_at(&default_memory_path()?, kind)
}

pub fn list_records_at(path: &Path, kind: Option<MemoryKind>) -> Result<Vec<MemoryRecord>> {
    let mut store = load_store(path)?;
    let before = store.records.len();
    prune_expired(&mut store, now_unix_seconds());
    if store.records.len() != before {
        let _ = save_store(path, &store);
    }
    Ok(store
        .records
        .into_iter()
        .filter(|r| kind.is_none_or(|k| r.kind == k))
        .collect())
}

pub fn get_record(id: &str) -> Result<Option<MemoryRecord>> {
    get_record_at(&default_memory_path()?, id)
}

pub fn get_record_at(path: &Path, id: &str) -> Result<Option<MemoryRecord>> {
    let records = list_records_at(path, None)?;
    Ok(records.into_iter().find(|r| r.id == id))
}

pub fn forget_record(id: &str) -> Result<bool> {
    forget_record_at(&default_memory_path()?, id)
}

pub fn forget_record_at(path: &Path, id: &str) -> Result<bool> {
    let mut store = load_store(path)?;
    let before = store.records.len();
    store.records.retain(|r| r.id != id);
    let removed = store.records.len() < before;
    if removed {
        save_store(path, &store)?;
    }
    Ok(removed)
}

pub fn search_records(query: &str, limit: usize) -> Result<Vec<MemoryRecord>> {
    search_records_at(&default_memory_path()?, query, limit)
}

pub fn search_records_at(path: &Path, query: &str, limit: usize) -> Result<Vec<MemoryRecord>> {
    let tokens: Vec<String> = query
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let records = list_records_at(path, None)?;
    let mut scored: Vec<(usize, MemoryRecord)> = records
        .into_iter()
        .filter_map(|rec| {
            let haystack = format!(
                "{} {} {} {}",
                rec.content,
                rec.scope,
                rec.provenance,
                rec.kind.as_str()
            )
            .to_ascii_lowercase();
            let hits = tokens.iter().filter(|t| haystack.contains(t.as_str())).count();
            (hits > 0).then_some((hits, rec))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.created_unix_seconds.cmp(&a.1.created_unix_seconds))
    });
    scored.truncate(limit);
    Ok(scored.into_iter().map(|(_, r)| r).collect())
}

pub fn stats() -> Result<MemoryStats> {
    stats_at(&default_memory_path()?)
}

pub fn stats_at(path: &Path) -> Result<MemoryStats> {
    let records = list_records_at(path, None)?;
    let mut st = MemoryStats {
        total: records.len(),
        episodic: 0,
        semantic: 0,
        learning_evidence: 0,
    };
    for r in &records {
        match r.kind {
            MemoryKind::Episodic => st.episodic += 1,
            MemoryKind::Semantic => st.semantic += 1,
            MemoryKind::LearningEvidence => st.learning_evidence += 1,
        }
    }
    Ok(st)
}

fn validate_record_fields(scope: &str, provenance: &str, content: &str) -> Result<()> {
    if scope.trim().is_empty() || scope.len() > 64 {
        bail!("Memory scope must be between 1 and 64 bytes");
    }
    if provenance.trim().is_empty() || provenance.len() > 128 {
        bail!("Memory provenance must be between 1 and 128 bytes");
    }
    if content.trim().is_empty() || content.len() > MAX_CONTENT_BYTES {
        bail!("Memory content must be between 1 and {MAX_CONTENT_BYTES} bytes");
    }
    Ok(())
}

fn prune_expired(store: &mut MemoryStoreFile, now_secs: u64) {
    store.records.retain(|r| match r.retention_days {
        Some(days) => {
            let max_age = u64::from(days).saturating_mul(86_400);
            now_secs.saturating_sub(r.created_unix_seconds) <= max_age
        }
        None => true,
    });
}

fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_store(path: &Path) -> Result<MemoryStoreFile> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MemoryStoreFile::default())
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Could not inspect memory file {}", path.display()))
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("Memory store path must be a regular file, not a symlink");
    }
    if meta.len() > MAX_MEMORY_FILE_BYTES as u64 {
        bail!("Memory store exceeds {MAX_MEMORY_FILE_BYTES}-byte limit");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            bail!("Memory store file has permissions broader than 0600");
        }
    }
    let raw = fs::read(path)
        .with_context(|| format!("Could not read memory file {}", path.display()))?;
    let store: MemoryStoreFile =
        serde_json::from_slice(&raw).context("Memory store file is not valid JSON")?;
    if store.format_version != MEMORY_FORMAT_VERSION {
        bail!("Unsupported memory store format version {}", store.format_version);
    }
    Ok(store)
}

fn save_store(path: &Path, store: &MemoryStoreFile) -> Result<()> {
    let dir = path
        .parent()
        .context("Memory store path has no parent directory")?;
    ensure_private_directory(dir, "memory store")?;
    let bytes = serde_json::to_vec_pretty(store)?;
    if bytes.len() > MAX_MEMORY_FILE_BYTES {
        bail!("Memory store would exceed {MAX_MEMORY_FILE_BYTES}-byte limit");
    }

    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let (tmp_path, mut file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
            let p = dir.join(format!(".memory-{}-{id}.tmp", std::process::id()));
            match create_private_file(&p) {
                Ok(f) => Some(Ok((p, f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .context("Could not create temporary memory file")??;

    let write_res = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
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
        add_record_at, forget_record_at, get_record_at, search_records_at, stats_at, MemoryKind,
    };

    fn test_mem_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "forgeos-mem-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("memory.json")
    }

    #[test]
    fn memory_crud_search_stats_and_private_permissions() {
        let path = test_mem_path();
        let r1 = add_record_at(
            &path,
            MemoryKind::Semantic,
            "user",
            "user_input",
            "Prefer exporting LibreOffice Writer reports as PDF",
            Some(90),
            None,
        )
        .unwrap();
        let _r2 = add_record_at(
            &path,
            MemoryKind::Episodic,
            "app:firefox",
            "agent_run",
            "Verified Firefox navigation task in 2 steps",
            Some(30),
            Some("task-1".to_owned()),
        )
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }

        let st = stats_at(&path).unwrap();
        assert_eq!(st.total, 2);
        assert_eq!(st.semantic, 1);
        assert_eq!(st.episodic, 1);

        let hits = search_records_at(&path, "exporting PDF Writer", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, r1.id);

        assert!(get_record_at(&path, &r1.id).unwrap().is_some());
        assert!(forget_record_at(&path, &r1.id).unwrap());
        assert!(get_record_at(&path, &r1.id).unwrap().is_none());

        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }
}
