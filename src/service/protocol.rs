use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

pub const IPC_PROTOCOL_VERSION: u32 = 1;
pub const MAX_IPC_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_TASK_TEXT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum IpcRequestKind {
    #[serde(rename = "health")]
    Health,
    #[serde(rename = "task.submit")]
    TaskSubmit,
    #[serde(rename = "task.status")]
    TaskStatus,
    #[serde(rename = "task.cancel")]
    TaskCancel,
    #[serde(rename = "task.approve")]
    TaskApprove,
    #[serde(rename = "skill.list")]
    SkillList,
    #[serde(rename = "memory.search")]
    MemorySearch,
    #[serde(rename = "voice.session.start")]
    VoiceSessionStart,
    #[serde(rename = "voice.session.stop")]
    VoiceSessionStop,
    #[serde(rename = "voice.status")]
    VoiceStatus,
    #[serde(rename = "voice.config.set")]
    VoiceConfigSet,
    #[serde(rename = "dashboard.snapshot")]
    DashboardSnapshot,
    #[serde(rename = "service.shutdown")]
    ServiceShutdown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IpcRequest {
    pub protocol_version: u32,
    pub request_id: String,
    pub auth_token: String,
    pub kind: IpcRequestKind,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IpcResponse {
    pub protocol_version: u32,
    pub request_id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl IpcResponse {
    pub fn ok(request_id: impl Into<String>, data: Value) -> Self {
        Self {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: request_id.into(),
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: request_id.into(),
            ok: false,
            data: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSubmitPayload {
    pub task: String,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub max_seconds: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub cloud_opt_in: Option<bool>,
}

impl TaskSubmitPayload {
    pub fn validate(&self) -> Result<()> {
        if self.task.trim().is_empty() || self.task.len() > MAX_TASK_TEXT_BYTES {
            bail!("Task text must be between 1 and {MAX_TASK_TEXT_BYTES} bytes");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStatusPayload {
    #[serde(default)]
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCancelPayload {
    pub task_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAction {
    Approve,
    Deny,
    Cancel,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceConfigSetPayload {
    #[serde(default)]
    pub stt_enabled: Option<bool>,
    #[serde(default)]
    pub tts_enabled: Option<bool>,
    #[serde(default)]
    pub wake_enabled: Option<bool>,
    #[serde(default)]
    pub wake_phrase: Option<String>,
    #[serde(default)]
    pub muted: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySearchPayload {
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskApprovePayload {
    pub task_id: String,
    pub decision: ApprovalAction,
}

pub fn parse_request_line(line: &str) -> Result<IpcRequest> {
    if line.len() > MAX_IPC_MESSAGE_BYTES {
        bail!("IPC request exceeds {MAX_IPC_MESSAGE_BYTES}-byte limit");
    }
    let req: IpcRequest =
        serde_json::from_str(line).context("Malformed IPC JSON request envelope")?;
    if req.protocol_version != IPC_PROTOCOL_VERSION {
        bail!(
            "Unsupported IPC protocol_version {} (expected {IPC_PROTOCOL_VERSION})",
            req.protocol_version
        );
    }
    if req.request_id.trim().is_empty() || req.request_id.len() > 128 {
        bail!("IPC request_id must be between 1 and 128 characters");
    }
    if req.auth_token.is_empty() || req.auth_token.len() > 256 {
        bail!("IPC auth_token is missing or invalid");
    }
    Ok(req)
}

pub fn default_socket_path() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("service.sock"))
}

pub fn default_token_path() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("service.token"))
}

/// Generate a fresh per-user random hex token and persist it with 0600 permissions.
pub fn write_fresh_auth_token(token_path: &Path) -> Result<String> {
    let dir = token_path
        .parent()
        .context("Token path has no parent directory")?;
    ensure_private_directory(dir, "service auth token")?;

    let token = generate_random_hex_token()?;
    if token_path.exists() {
        let meta = fs::symlink_metadata(token_path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            bail!("Service token path must not be a symlink or directory");
        }
        fs::remove_file(token_path)?;
    }
    let mut file = create_private_file(token_path)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    Ok(token)
}

pub fn read_auth_token(token_path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(token_path)
        .with_context(|| format!("Service auth token not found at {}; is the service running?", token_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("Service auth token path must be a regular file, not a symlink");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            bail!("Service auth token file has permissions broader than 0600");
        }
    }
    let token = fs::read_to_string(token_path)
        .with_context(|| format!("Could not read service auth token at {}", token_path.display()))?
        .trim()
        .to_owned();
    if token.len() < 32 {
        bail!("Service auth token is unexpectedly short");
    }
    Ok(token)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_random_hex_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut urandom =
            fs::File::open("/dev/urandom").context("Could not open /dev/urandom for IPC token")?;
        urandom.read_exact(&mut bytes)?;
    }
    #[cfg(not(unix))]
    {
        bail!("Local IPC token generation is currently implemented for Unix platforms");
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::{constant_time_eq, parse_request_line, IpcRequestKind};

    #[test]
    fn validates_ipc_request_envelope_and_rejects_malformed() {
        let valid = r#"{"protocol_version":1,"request_id":"req-1","auth_token":"abc123","kind":"health","payload":{}}"#;
        let parsed = parse_request_line(valid).unwrap();
        assert_eq!(parsed.kind, IpcRequestKind::Health);

        // Wrong protocol version
        let bad_ver = r#"{"protocol_version":2,"request_id":"req-1","auth_token":"abc","kind":"health"}"#;
        assert!(parse_request_line(bad_ver).is_err());

        // Unknown field rejected
        let extra = r#"{"protocol_version":1,"request_id":"req-1","auth_token":"abc","kind":"health","extra":1}"#;
        assert!(parse_request_line(extra).is_err());

        // Constant-time comparison
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }
}
