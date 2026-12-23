use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    desktop::{LaunchTarget, SemanticEvent, MAX_SEMANTIC_EVENTS},
    storage::{create_private_file, data_home_directory, ensure_private_directory},
};

const DRAFT_FORMAT_VERSION: u32 = 1;
const MAX_DRAFT_NAME_CHARS: usize = 120;
const MAX_CREATE_ATTEMPTS: u32 = 32;
const MAX_DRAFT_FILE_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TeachingDraft {
    pub format_version: u32,
    pub kind: String,
    pub executable: bool,
    pub name: String,
    pub application: String,
    pub created_unix_seconds: u64,
    pub events: Vec<SemanticEvent>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct TeachingDraftSummary {
    pub filename: String,
    pub name: String,
    pub application: String,
    pub created_unix_seconds: u64,
    pub event_count: usize,
    pub executable: bool,
}

pub fn validate_draft_name(raw_name: &str) -> Result<String> {
    let name = raw_name.trim();
    if name.is_empty() {
        bail!("Draft name must not be empty");
    }
    if name.chars().count() > MAX_DRAFT_NAME_CHARS {
        bail!("Draft name must be at most {MAX_DRAFT_NAME_CHARS} characters");
    }
    if name.chars().any(char::is_control) {
        bail!("Draft name must not contain control characters");
    }
    Ok(name.to_owned())
}

pub fn new_teaching_draft(
    name: String,
    application: LaunchTarget,
    events: Vec<SemanticEvent>,
) -> Result<TeachingDraft> {
    if events.is_empty() {
        bail!("Cannot save an empty teaching draft");
    }
    if events.len() > MAX_SEMANTIC_EVENTS {
        bail!("Teaching draft exceeds the {MAX_SEMANTIC_EVENTS}-event limit");
    }
    if events.iter().any(|event| {
        event.kind.chars().count() > 32
            || event.role.chars().count() > 80
            || event
                .name
                .as_ref()
                .is_some_and(|name| name.chars().count() > 160)
            || event
                .detail
                .as_ref()
                .is_some_and(|detail| detail.chars().count() > 80)
    }) {
        bail!("Teaching draft contains an event field that exceeds its size limit");
    }
    let created_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("System clock is before the Unix epoch")?
        .as_secs();

    Ok(TeachingDraft {
        format_version: DRAFT_FORMAT_VERSION,
        kind: "reference_trace".to_owned(),
        executable: false,
        name: validate_draft_name(&name)?,
        application: application.id().to_owned(),
        created_unix_seconds,
        events,
    })
}

pub fn save_teaching_draft(draft: &TeachingDraft) -> Result<PathBuf> {
    let directory = teaching_drafts_directory()?;
    ensure_private_directory(&directory, "teaching-draft")?;
    let content = serde_json::to_vec_pretty(draft).context("Could not serialize teaching draft")?;

    for suffix in 0..MAX_CREATE_ATTEMPTS {
        let filename = format!(
            "{}-{}-{}-{suffix}.json",
            draft.application,
            draft.created_unix_seconds,
            std::process::id()
        );
        let path = directory.join(filename);
        match create_private_file(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(&content).and_then(|()| file.sync_all()) {
                    let cleanup = fs::remove_file(&path);
                    return match cleanup {
                        Ok(()) => Err(error).with_context(|| {
                            format!("Could not write teaching draft {}", path.display())
                        }),
                        Err(cleanup_error) => Err(error).context(format!(
                            "Could not write teaching draft {}; cleanup also failed: {cleanup_error}",
                            path.display()
                        )),
                    };
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Could not create teaching draft {}", path.display()))
            }
        }
    }

    bail!("Could not allocate a unique teaching draft filename")
}

pub fn list_teaching_drafts() -> Result<Vec<TeachingDraftSummary>> {
    list_teaching_drafts_at(&teaching_drafts_directory()?)
}

pub fn read_teaching_draft(filename: &str) -> Result<TeachingDraft> {
    read_teaching_draft_at(&teaching_drafts_directory()?, filename)
}

pub fn delete_teaching_draft(filename: &str) -> Result<()> {
    delete_teaching_draft_at(&teaching_drafts_directory()?, filename)
}

fn list_teaching_drafts_at(directory: &Path) -> Result<Vec<TeachingDraftSummary>> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Could not inspect teaching-draft directory {}",
                    directory.display()
                )
            })
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("Teaching-draft path must be a real directory, not a symlink or file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("Teaching-draft directory has permissions broader than 0700");
        }
    }

    let mut summaries = Vec::new();
    for entry in fs::read_dir(directory).with_context(|| {
        format!(
            "Could not read teaching-draft directory {}",
            directory.display()
        )
    })? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let filename = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Teaching-draft filename is not valid Unicode"))?;
        let draft = load_draft_file(&path)?;
        summaries.push(TeachingDraftSummary {
            filename,
            name: draft.name,
            application: draft.application,
            created_unix_seconds: draft.created_unix_seconds,
            event_count: draft.events.len(),
            executable: draft.executable,
        });
    }
    summaries.sort_by(|a, b| {
        b.created_unix_seconds
            .cmp(&a.created_unix_seconds)
            .then_with(|| a.filename.cmp(&b.filename))
    });
    Ok(summaries)
}

fn read_teaching_draft_at(directory: &Path, filename: &str) -> Result<TeachingDraft> {
    let path = resolve_draft_path(directory, filename)?;
    load_draft_file(&path)
}

fn delete_teaching_draft_at(directory: &Path, filename: &str) -> Result<()> {
    let path = resolve_draft_path(directory, filename)?;
    let _ = load_draft_file(&path)?;
    fs::remove_file(&path)
        .with_context(|| format!("Could not delete teaching draft {}", path.display()))
}

fn resolve_draft_path(directory: &Path, filename: &str) -> Result<PathBuf> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || !filename.ends_with(".json")
    {
        bail!("Draft filename must be a simple .json filename without path separators");
    }
    Ok(directory.join(filename))
}

fn load_draft_file(path: &Path) -> Result<TeachingDraft> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("Could not inspect teaching draft {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("Teaching draft must be a regular file, not a symlink or directory");
    }
    if metadata.len() > MAX_DRAFT_FILE_BYTES as u64 {
        bail!("Teaching draft exceeds the {MAX_DRAFT_FILE_BYTES}-byte limit");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("Teaching draft has permissions broader than 0600");
        }
    }
    let contents = fs::read(path)
        .with_context(|| format!("Could not read teaching draft {}", path.display()))?;
    if contents.len() > MAX_DRAFT_FILE_BYTES {
        bail!("Teaching draft exceeds the {MAX_DRAFT_FILE_BYTES}-byte limit");
    }
    let draft: TeachingDraft = serde_json::from_slice(&contents)
        .with_context(|| format!("Teaching draft {} is not valid JSON", path.display()))?;
    if draft.format_version != DRAFT_FORMAT_VERSION || draft.executable {
        bail!(
            "Teaching draft {} has invalid version or executable flag",
            path.display()
        );
    }
    Ok(draft)
}

fn teaching_drafts_directory() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("teaching-drafts"))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{
        delete_teaching_draft_at, list_teaching_drafts_at, new_teaching_draft,
        read_teaching_draft_at, validate_draft_name,
    };
    use crate::{
        desktop::{LaunchTarget, SemanticEvent},
        storage::{create_private_file, ensure_private_directory},
    };

    fn test_drafts_dir() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forgeos-drafts-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        ensure_private_directory(&dir, "test-drafts").unwrap();
        dir
    }

    #[test]
    fn validates_and_trims_draft_names() {
        assert_eq!(
            validate_draft_name("  Browser flow  ").unwrap(),
            "Browser flow"
        );
        assert!(validate_draft_name("   ").is_err());
        assert!(validate_draft_name("name\nwith newline").is_err());
        assert!(validate_draft_name(&"x".repeat(121)).is_err());
    }

    #[test]
    fn new_teaching_drafts_are_explicitly_non_executable() {
        let draft = new_teaching_draft(
            "Browser workflow".to_owned(),
            LaunchTarget::Firefox,
            vec![SemanticEvent {
                kind: "focus".to_owned(),
                role: "PushButton".to_owned(),
                name: Some("Open".to_owned()),
                detail: None,
            }],
        )
        .unwrap();
        assert_eq!(draft.kind, "reference_trace");
        assert!(!draft.executable);
    }

    #[test]
    fn lists_reads_deletes_and_rejects_path_traversal() {
        let dir = test_drafts_dir();
        assert!(list_teaching_drafts_at(&dir).unwrap().is_empty());

        let draft = new_teaching_draft(
            "Sample flow".to_owned(),
            LaunchTarget::Writer,
            vec![SemanticEvent {
                kind: "focus".to_owned(),
                role: "DocumentText".to_owned(),
                name: None,
                detail: None,
            }],
        )
        .unwrap();
        let bytes = serde_json::to_vec_pretty(&draft).unwrap();
        let mut file = create_private_file(&dir.join("sample.json")).unwrap();
        file.write_all(&bytes).unwrap();

        let listed = list_teaching_drafts_at(&dir).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].filename, "sample.json");
        assert_eq!(listed[0].name, "Sample flow");

        let loaded = read_teaching_draft_at(&dir, "sample.json").unwrap();
        assert!(!loaded.executable);
        assert_eq!(loaded.events.len(), 1);

        assert!(read_teaching_draft_at(&dir, "../sample.json").is_err());
        assert!(delete_teaching_draft_at(&dir, "sub/sample.json").is_err());

        delete_teaching_draft_at(&dir, "sample.json").unwrap();
        assert!(list_teaching_drafts_at(&dir).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
