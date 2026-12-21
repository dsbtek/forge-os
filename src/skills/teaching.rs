use std::{
    env, fs,
    fs::{DirBuilder, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::desktop::{LaunchTarget, SemanticEvent, MAX_SEMANTIC_EVENTS};

const DRAFT_FORMAT_VERSION: u32 = 1;
const MAX_DRAFT_NAME_CHARS: usize = 120;
const MAX_CREATE_ATTEMPTS: u32 = 32;

#[derive(Serialize)]
pub struct TeachingDraft {
    pub format_version: u32,
    pub kind: &'static str,
    pub executable: bool,
    pub name: String,
    pub application: &'static str,
    pub created_unix_seconds: u64,
    pub events: Vec<SemanticEvent>,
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
            || event.name.as_ref().is_some_and(|name| name.chars().count() > 160)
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
        kind: "reference_trace",
        executable: false,
        name: validate_draft_name(&name)?,
        application: application.id(),
        created_unix_seconds,
        events,
    })
}

pub fn save_teaching_draft(draft: &TeachingDraft) -> Result<PathBuf> {
    let directory = teaching_drafts_directory()?;
    ensure_private_directory(&directory)?;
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

fn teaching_drafts_directory() -> Result<PathBuf> {
    let data_home = match env::var_os("XDG_DATA_HOME") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(
            env::var_os("HOME").context("Neither XDG_DATA_HOME nor HOME is set")?,
        )
        .join(".local")
        .join("share"),
    };
    if !data_home.is_absolute() {
        bail!("XDG_DATA_HOME must be an absolute path");
    }
    Ok(data_home.join("forgeos").join("teaching-drafts"))
}

fn ensure_private_directory(path: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("Could not create private teaching-draft directory"),
    }

    let metadata =
        fs::symlink_metadata(path).context("Could not inspect teaching-draft directory")?;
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
    Ok(())
}

fn create_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::{new_teaching_draft, validate_draft_name};
    use crate::desktop::{LaunchTarget, SemanticEvent};

    #[test]
    fn validates_and_trims_draft_names() {
        assert_eq!(validate_draft_name("  Browser flow  ").unwrap(), "Browser flow");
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
}
