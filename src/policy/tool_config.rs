use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

const POLICY_FORMAT_VERSION: u32 = 1;
const MAX_POLICY_FILE_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, ValueEnum)]
pub enum ToolId {
    #[value(name = "app.launch")]
    #[serde(rename = "app.launch")]
    AppLaunch,
    #[value(name = "ui.observe")]
    #[serde(rename = "ui.observe")]
    UiObserve,
    #[value(name = "ui.activate")]
    #[serde(rename = "ui.activate")]
    UiActivate,
    #[value(name = "ui.type_text")]
    #[serde(rename = "ui.type_text")]
    UiTypeText,
    #[value(name = "ui.screenshot")]
    #[serde(rename = "ui.screenshot")]
    UiScreenshot,
    #[value(name = "browser.navigate")]
    #[serde(rename = "browser.navigate")]
    BrowserNavigate,
    #[value(name = "document.create")]
    #[serde(rename = "document.create")]
    DocumentCreate,
    #[value(name = "document.edit")]
    #[serde(rename = "document.edit")]
    DocumentEdit,
    #[value(name = "web.search")]
    #[serde(rename = "web.search")]
    WebSearch,
    #[value(name = "workspace.read")]
    #[serde(rename = "workspace.read")]
    WorkspaceRead,
    #[value(name = "workspace.write")]
    #[serde(rename = "workspace.write")]
    WorkspaceWrite,
    #[value(name = "fs.move")]
    #[serde(rename = "fs.move")]
    FsMove,
    #[value(name = "shell.run")]
    #[serde(rename = "shell.run")]
    ShellRun,
    #[value(name = "net.fetch")]
    #[serde(rename = "net.fetch")]
    NetFetch,
    #[value(name = "mcp.call")]
    #[serde(rename = "mcp.call")]
    McpCall,
    #[value(name = "system.input")]
    #[serde(rename = "system.input")]
    SystemInput,
}

impl ToolId {
    pub const ALL: [ToolId; 16] = [
        Self::AppLaunch,
        Self::UiObserve,
        Self::UiActivate,
        Self::UiTypeText,
        Self::UiScreenshot,
        Self::BrowserNavigate,
        Self::DocumentCreate,
        Self::DocumentEdit,
        Self::WebSearch,
        Self::WorkspaceRead,
        Self::WorkspaceWrite,
        Self::FsMove,
        Self::ShellRun,
        Self::NetFetch,
        Self::McpCall,
        Self::SystemInput,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppLaunch => "app.launch",
            Self::UiObserve => "ui.observe",
            Self::UiActivate => "ui.activate",
            Self::UiTypeText => "ui.type_text",
            Self::UiScreenshot => "ui.screenshot",
            Self::BrowserNavigate => "browser.navigate",
            Self::DocumentCreate => "document.create",
            Self::DocumentEdit => "document.edit",
            Self::WebSearch => "web.search",
            Self::WorkspaceRead => "workspace.read",
            Self::WorkspaceWrite => "workspace.write",
            Self::FsMove => "fs.move",
            Self::ShellRun => "shell.run",
            Self::NetFetch => "net.fetch",
            Self::McpCall => "mcp.call",
            Self::SystemInput => "system.input",
        }
    }

    pub fn default_mode(self) -> ToolApprovalMode {
        match self {
            Self::AppLaunch
            | Self::UiObserve
            | Self::BrowserNavigate
            | Self::McpCall
            | Self::ShellRun
            | Self::SystemInput
            | Self::WebSearch
            | Self::NetFetch => ToolApprovalMode::Ask,
            Self::UiActivate
            | Self::UiTypeText
            | Self::UiScreenshot
            | Self::DocumentCreate
            | Self::DocumentEdit
            | Self::WorkspaceRead
            | Self::WorkspaceWrite
            | Self::FsMove => ToolApprovalMode::Disabled,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalMode {
    Disabled,
    Ask,
    Auto,
}

impl ToolApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Ask => "ask",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ToolPolicyStore {
    format_version: u32,
    tools: BTreeMap<ToolId, ToolApprovalMode>,
}

impl Default for ToolPolicyStore {
    fn default() -> Self {
        let mut tools = BTreeMap::new();
        for tool in ToolId::ALL {
            tools.insert(tool, tool.default_mode());
        }
        Self {
            format_version: POLICY_FORMAT_VERSION,
            tools,
        }
    }
}

/// Return all configured tools and their current approval mode.
pub fn status() -> Result<Vec<(ToolId, ToolApprovalMode)>> {
    status_at(&policy_path()?)
}

fn status_at(path: &Path) -> Result<Vec<(ToolId, ToolApprovalMode)>> {
    let store = load_store(path)?;
    Ok(ToolId::ALL
        .iter()
        .map(|&tool| {
            let mode = store
                .tools
                .get(&tool)
                .copied()
                .unwrap_or_else(|| tool.default_mode());
            (tool, mode)
        })
        .collect())
}

fn mode_for_at(path: &Path, tool: ToolId) -> Result<ToolApprovalMode> {
    let store = load_store(path)?;
    Ok(store
        .tools
        .get(&tool)
        .copied()
        .unwrap_or_else(|| tool.default_mode()))
}

/// Set the approval mode for a specific tool in the local private policy file.
pub fn set_mode(tool: ToolId, mode: ToolApprovalMode) -> Result<()> {
    set_mode_at(&policy_path()?, tool, mode)
}

fn set_mode_at(path: &Path, tool: ToolId, mode: ToolApprovalMode) -> Result<()> {
    let mut store = load_store(path)?;
    store.tools.insert(tool, mode);
    save_store(path, &store)
}

/// Reset all tool approval modes to safe defaults.
pub fn reset() -> Result<()> {
    reset_at(&policy_path()?)
}

fn reset_at(path: &Path) -> Result<()> {
    save_store(path, &ToolPolicyStore::default())
}

/// Authorize execution of `tool` according to the user's configured policy.
pub fn authorize_tool<F>(tool: ToolId, action_summary: &str, prompt_fn: F) -> Result<bool>
where
    F: FnOnce() -> Result<bool>,
{
    authorize_tool_at(&policy_path()?, tool, action_summary, prompt_fn)
}

fn authorize_tool_at<F>(
    path: &Path,
    tool: ToolId,
    action_summary: &str,
    prompt_fn: F,
) -> Result<bool>
where
    F: FnOnce() -> Result<bool>,
{
    match mode_for_at(path, tool)? {
        ToolApprovalMode::Disabled => {
            bail!(
                "Tool '{}' is disabled by policy. Enable it with `forgeos policy set {} ask` (or `auto`).",
                tool.as_str(),
                tool.as_str()
            );
        }
        ToolApprovalMode::Ask => prompt_fn(),
        ToolApprovalMode::Auto => {
            eprintln!(
                "Auto-approved by tool policy ({}): {}",
                tool.as_str(),
                action_summary
            );
            Ok(true)
        }
    }
}

fn policy_path() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("tool-policy.json"))
}

fn load_store(path: &Path) -> Result<ToolPolicyStore> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ToolPolicyStore::default())
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Could not inspect tool policy file {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("Tool policy path must be a regular file, not a symlink or directory");
    }
    if metadata.len() > MAX_POLICY_FILE_BYTES as u64 {
        bail!("Tool policy file exceeds the {MAX_POLICY_FILE_BYTES}-byte limit");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("Tool policy file has permissions broader than 0600");
        }
    }

    let contents = fs::read(path)
        .with_context(|| format!("Could not read tool policy file {}", path.display()))?;
    if contents.len() > MAX_POLICY_FILE_BYTES {
        bail!("Tool policy file exceeds the {MAX_POLICY_FILE_BYTES}-byte limit");
    }
    let store: ToolPolicyStore = serde_json::from_slice(&contents)
        .context("Tool policy file is not valid ForgeOS policy JSON")?;
    if store.format_version != POLICY_FORMAT_VERSION {
        bail!(
            "Unsupported tool policy format version {}",
            store.format_version
        );
    }
    Ok(store)
}

fn save_store(path: &Path, store: &ToolPolicyStore) -> Result<()> {
    let directory = path
        .parent()
        .context("Tool policy file path has no parent directory")?;
    ensure_private_directory(directory, "tool policy")?;
    let contents = serde_json::to_vec_pretty(store).context("Could not serialize tool policy")?;
    if contents.len() > MAX_POLICY_FILE_BYTES {
        bail!("Tool policy file would exceed the {MAX_POLICY_FILE_BYTES}-byte limit");
    }

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let (temporary_path, mut file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temp_path = directory.join(format!(".tool-policy-{}-{id}.tmp", std::process::id()));
            match create_private_file(&temp_path) {
                Ok(file) => Some(Ok((temp_path, file))),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .context("Could not allocate a temporary tool policy file")??;

    let write_result = file.write_all(&contents).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let cleanup = fs::remove_file(&temporary_path);
        return match cleanup {
            Ok(()) => Err(error).context("Could not write temporary tool policy file"),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not write temporary tool policy file; cleanup also failed: {cleanup_error}"
            )),
        };
    }
    if let Err(error) = fs::rename(&temporary_path, path) {
        let cleanup = fs::remove_file(&temporary_path);
        return match cleanup {
            Ok(()) => Err(error).with_context(|| {
                format!(
                    "Could not atomically update tool policy file {}",
                    path.display()
                )
            }),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not update tool policy file {}; temporary-file cleanup also failed: {cleanup_error}",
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
        authorize_tool_at, mode_for_at, reset_at, set_mode_at, status_at, ToolApprovalMode, ToolId,
    };

    fn test_policy_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-policy-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("tool-policy.json")
    }

    #[test]
    fn defaults_are_ask_or_disabled_and_never_auto() {
        let path = test_policy_path();
        let entries = status_at(&path).unwrap();
        assert!(!entries
            .iter()
            .any(|(_, mode)| *mode == ToolApprovalMode::Auto));
        assert_eq!(
            mode_for_at(&path, ToolId::BrowserNavigate).unwrap(),
            ToolApprovalMode::Ask
        );
        assert_eq!(
            mode_for_at(&path, ToolId::FsMove).unwrap(),
            ToolApprovalMode::Disabled
        );
        assert_eq!(
            mode_for_at(&path, ToolId::WorkspaceRead).unwrap(),
            ToolApprovalMode::Disabled
        );
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn set_mode_persists_with_private_permissions_and_supports_reset() {
        let path = test_policy_path();
        set_mode_at(&path, ToolId::WorkspaceWrite, ToolApprovalMode::Auto).unwrap();
        assert_eq!(
            mode_for_at(&path, ToolId::WorkspaceWrite).unwrap(),
            ToolApprovalMode::Auto
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = fs::metadata(&path).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o077, 0);
        }
        reset_at(&path).unwrap();
        assert_eq!(
            mode_for_at(&path, ToolId::WorkspaceWrite).unwrap(),
            ToolApprovalMode::Disabled
        );
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn authorize_tool_respects_disabled_ask_and_auto() {
        let path = test_policy_path();
        assert!(authorize_tool_at(&path, ToolId::FsMove, "move", || Ok(true)).is_err());

        set_mode_at(&path, ToolId::FsMove, ToolApprovalMode::Ask).unwrap();
        assert!(!authorize_tool_at(&path, ToolId::FsMove, "move", || Ok(false)).unwrap());
        assert!(authorize_tool_at(&path, ToolId::FsMove, "move", || Ok(true)).unwrap());

        set_mode_at(&path, ToolId::FsMove, ToolApprovalMode::Auto).unwrap();
        let authorized = authorize_tool_at(&path, ToolId::FsMove, "move", || {
            panic!("prompt_fn must not be called in auto mode")
        })
        .unwrap();
        assert!(authorized);

        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
