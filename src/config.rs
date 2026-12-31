use anyhow::{Context, Result};
use clap::Parser;
use reqwest::Url;
use std::{
    env,
    net::IpAddr,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
#[clap(rename_all = "kebab-case")]
pub enum ModelProviderSelection {
    /// Automatically prefer Gemini when GEMINI_API_KEY is set, otherwise use local LLAMA_BASE_URL
    #[default]
    Auto,
    /// Use Google Gemini Interactions API (requires GEMINI_API_KEY)
    Gemini,
    /// Force local OpenAI-compatible model server (LLAMA_BASE_URL / LLAMA_MODEL)
    Local,
}

#[derive(Parser, Debug)]
#[command(name = "forgeos", version, about = "Local-first desktop agent")]
pub struct Cli {
    /// Model provider selection: auto (prefer Gemini when GEMINI_API_KEY is set), gemini, or local
    #[arg(long, env = "MODEL_PROVIDER", value_enum, default_value_t = ModelProviderSelection::Auto)]
    pub provider: ModelProviderSelection,

    /// Base URL for the local OpenAI-compatible model server
    #[arg(long, env = "LLAMA_BASE_URL", default_value = "http://127.0.0.1:8080")]
    pub llama_url: String,

    /// Model identifier served by the local model server
    #[arg(long, env = "LLAMA_MODEL", default_value = "general-assistant")]
    pub model: String,

    /// Base URL for the Gemini API (used when provider resolves to Gemini)
    #[arg(
        long,
        env = "GEMINI_BASE_URL",
        default_value = "https://generativelanguage.googleapis.com"
    )]
    pub gemini_base_url: String,

    /// Gemini model identifier (used when provider resolves to Gemini)
    #[arg(long, env = "GEMINI_MODEL", default_value = "gemini-4-hydrogen")]
    pub gemini_model: String,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Check whether the configured model server is reachable
    CheckModel,
    /// List planned automation capabilities
    Skills,
    /// List allow-listed desktop applications for the current platform
    Apps,
    /// Print the cross-platform capability compatibility matrix (Linux, Windows, macOS)
    Platform,
    /// Validate a local Version 1 skill manifest without installing or executing it
    ValidateSkill {
        /// Path to a JSON skill manifest
        path: PathBuf,
    },
    /// Install a supported navigation skill as an immutable local version
    InstallSkill {
        /// Path to a JSON skill manifest
        path: PathBuf,
    },
    /// Activate an installed skill version for task matching
    ActivateSkill {
        /// Installed skill ID
        id: String,
        /// Installed semantic version
        version: String,
    },
    /// Roll back an active skill to its previous version
    RollbackSkill {
        /// Installed skill ID
        id: String,
    },
    /// List installed, runnable local skill versions
    ListInstalledSkills,
    /// Retrieve the most relevant installed skills for a natural-language task
    RetrieveSkills {
        /// Natural-language task description
        task: String,
    },
    /// Inspect or configure per-tool approval policies (disabled, ask, auto)
    Policy {
        #[command(subcommand)]
        action: PolicyCommand,
    },
    /// Configure optional voice-to-text (STT) and text-to-voice (TTS) settings
    Voice {
        #[command(subcommand)]
        action: VoiceCommand,
    },
    /// Register and invoke external MCP servers (e.g. Slack) under tool policy
    Mcp {
        #[command(subcommand)]
        action: McpCommand,
    },
    /// Run a validated skill manifest
    RunSkill {
        /// Path to a JSON skill manifest
        path: PathBuf,
        /// Optional user-provided HTTP(S) URL for browser-navigation skills
        url: Option<String>,
    },
    /// Run one installed skill by its exact ID and version
    RunInstalledSkill {
        /// Installed skill ID
        id: String,
        /// Installed semantic version
        version: String,
        /// Optional user-provided HTTP(S) URL for browser-navigation skills
        url: Option<String>,
    },
    /// Match a supported installed skill to an explicit browser-navigation task
    RunTask {
        /// Natural-language task description
        task: String,
        /// User-provided HTTP(S) URL for the skill
        url: String,
    },
    /// Inspect or manage opt-in local execution history
    History {
        #[command(subcommand)]
        action: HistoryCommand,
    },
    /// Ask for confirmation, then launch one allow-listed application
    Launch {
        #[arg(value_enum)]
        application: crate::desktop::LaunchTarget,
    },
    /// Ask for confirmation, then open a user-provided HTTP(S) URL in Firefox
    Navigate {
        /// HTTP(S) URL to open
        url: String,
    },
    /// Ask for consent, then observe a bounded accessibility tree for an app's active window
    Observe {
        #[arg(value_enum)]
        application: crate::desktop::LaunchTarget,
    },
    /// Ask for consent and record a bounded semantic teaching trace
    Teach {
        #[arg(value_enum)]
        application: crate::desktop::LaunchTarget,
    },
    /// Inspect or delete saved non-executable teaching drafts
    Drafts {
        #[command(subcommand)]
        action: DraftsCommand,
    },
    /// Ask the model for a structured plan without executing actions
    Plan {
        /// The computer task to plan
        task: String,
    },
    /// Inspect, validate, or retrieve Phase 2 SKILL.md packages
    SkillsV2 {
        #[command(subcommand)]
        action: SkillsV2Command,
    },
    /// Inspect, search, add, or delete local memory records (episodic, semantic, learning evidence)
    Memory {
        #[command(subcommand)]
        action: MemoryCommand,
    },
    /// Run the repeatable Phase 6 safety and reliability evaluation suite
    Eval,
    /// Manage optional cloud learning, local contribution queue, and signed skill releases (Phase 10)
    Learning {
        #[command(subcommand)]
        action: LearningCommand,
    },
    /// Serve the Phase 9 Control Center UI (loopback-only bridge to the background service)
    Ui {
        /// Bind host address (defaults to 127.0.0.1; set 0.0.0.0 inside a container)
        #[arg(long, env = "FORGEOS_UI_HOST", default_value = "127.0.0.1")]
        host: String,
        /// Port to listen on
        #[arg(long, env = "FORGEOS_UI_PORT", default_value_t = 4789)]
        port: u16,
    },
    /// Manage or talk to the Phase 5 background service over authenticated local IPC
    Service {
        #[command(subcommand)]
        action: ServiceCommand,
    },
    /// Run the Phase 1 bounded, policy-gated tool-calling agent loop
    Agent {
        /// Natural-language task for the agent
        task: String,
        /// Maximum number of loop steps
        #[arg(long, default_value_t = 12)]
        max_steps: usize,
        /// Maximum wall-clock duration in seconds
        #[arg(long, default_value_t = 120)]
        max_seconds: u64,
        /// Maximum total model tokens
        #[arg(long, default_value_t = 32_000)]
        max_tokens: u64,
        /// Explicitly opt in to sending task text to a non-loopback cloud model endpoint
        #[arg(long, default_value_t = false)]
        cloud_opt_in: bool,
        /// Optional skill name to save a reviewable SKILL.md draft if the run ends Verified
        #[arg(long)]
        save_draft: Option<String>,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum LearningCommand {
    /// Show cloud contribution status (disabled by default) and pending queue count
    Status,
    /// Explicitly opt in to queueing minimized local experience records
    Enable,
    /// Disable cloud contribution
    Disable,
    /// Preview all pending contribution records in the local queue
    PreviewQueue,
    /// Clear all pending contribution records from the local queue
    ClearQueue,
    /// Verify a signed skill release JSON file against SHA-256, publisher key, and local policy
    VerifyRelease {
        /// Path to a SignedSkillRelease JSON file
        path: PathBuf,
        /// Trusted publisher verification secret (or set FORGEOS_PUBLISHER_KEY)
        #[arg(long, env = "FORGEOS_PUBLISHER_KEY")]
        publisher_key: String,
    },
    /// Verify and install a signed skill release into local skills-v2/ (archiving prior version)
    InstallRelease {
        /// Path to a SignedSkillRelease JSON file
        path: PathBuf,
        /// Trusted publisher verification secret (or set FORGEOS_PUBLISHER_KEY)
        #[arg(long, env = "FORGEOS_PUBLISHER_KEY")]
        publisher_key: String,
    },
    /// Offline rollback of a user-installed v2 skill to its last archived version
    RollbackV2 {
        /// Skill name inside local skills-v2/
        name: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum MemoryCommand {
    /// List stored local memory records
    List {
        #[arg(long, value_enum)]
        kind: Option<crate::memory::MemoryKind>,
    },
    /// Search stored local memory records by keyword
    Search {
        /// Search query
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Show one memory record by ID
    Show {
        /// Memory record ID (e.g. mem-1)
        id: String,
    },
    /// Add a user-approved semantic fact or learning evidence record
    Add {
        /// Sanitized memory content (never store secrets)
        content: String,
        #[arg(long, value_enum, default_value_t = crate::memory::MemoryKind::Semantic)]
        kind: crate::memory::MemoryKind,
        #[arg(long, default_value = "user")]
        scope: String,
        #[arg(long)]
        retention_days: Option<u32>,
    },
    /// Delete a local memory record by ID
    Forget {
        /// Memory record ID to delete
        id: String,
    },
    /// Show memory counts by domain
    Stats,
}

#[derive(clap::Subcommand, Debug)]
pub enum ServiceCommand {
    /// Run the user-session background service on a private Unix domain socket
    Serve,
    /// Check background service health over local IPC
    Health,
    /// Submit a task to the running background service (survives CLI disconnect)
    Submit {
        /// Natural-language task description
        task: String,
        #[arg(long)]
        max_steps: Option<usize>,
        #[arg(long)]
        max_seconds: Option<u64>,
        #[arg(long)]
        max_tokens: Option<u64>,
        #[arg(long, default_value_t = false)]
        cloud_opt_in: bool,
    },
    /// Inspect one background task by ID, or list all service tasks
    Status {
        /// Optional task ID returned by `service submit`
        task_id: Option<String>,
    },
    /// Approve, deny, or cancel a pending action on a background task
    Approve {
        /// Task ID awaiting approval
        task_id: String,
        #[arg(value_enum)]
        decision: crate::service::protocol::ApprovalAction,
    },
    /// Cancel a running background task over local IPC
    Cancel {
        /// Task ID to cancel
        task_id: String,
    },
    /// Request graceful shutdown of the background service
    Stop,
}

#[derive(clap::Subcommand, Debug)]
pub enum SkillsV2Command {
    /// List discovered SKILL.md packages and their policy status
    List,
    /// Show metadata, policy status, and full instructions for one v2 skill
    Show {
        /// Skill name (e.g. firefox-basics)
        name: String,
    },
    /// Validate a SKILL.md package directory and any bundled recipes
    Validate {
        /// Path to a skill package directory containing SKILL.md
        path: PathBuf,
    },
    /// Retrieve the most relevant v2 skills for a natural-language task
    Retrieve {
        /// Natural-language task description
        task: String,
    },
    /// List local SKILL.md drafts created from verified runs
    DraftList,
    /// Promote a reviewed local SKILL.md draft after running the evaluation gate
    Promote {
        /// Draft skill name inside skill-drafts-v2/
        name: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum DraftsCommand {
    /// List saved non-executable teaching drafts
    List,
    /// Show the contents of a saved teaching draft
    Show {
        /// Draft filename inside the teaching-drafts directory
        filename: String,
    },
    /// Delete a saved teaching draft after confirmation
    Delete {
        /// Draft filename inside the teaching-drafts directory
        filename: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum HistoryCommand {
    /// Show whether history is enabled and how many entries are stored
    Status,
    /// Print saved skill-run metadata
    List,
    /// Enable recording metadata for future skill runs
    Enable,
    /// Disable recording without deleting existing entries
    Disable,
    /// Delete all saved history entries
    Clear,
    /// Set optional age-based retention in days (or 'none' to disable)
    Retention {
        /// Retention window in days (e.g. 30) or 'none'
        days: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum PolicyCommand {
    /// Show current approval mode for each policy-gated tool
    Status,
    /// Set the approval mode (disabled, ask, or auto) for a tool
    Set {
        #[arg(value_enum)]
        tool: crate::policy::tool_config::ToolId,
        #[arg(value_enum)]
        mode: crate::policy::tool_config::ToolApprovalMode,
    },
    /// Reset all tool approval modes to safe defaults
    Reset,
}

#[derive(clap::Subcommand, Debug)]
pub enum VoiceCommand {
    /// Show current voice-to-text (STT) and text-to-voice (TTS) status
    Status,
    /// Enable voice-to-text input (requires microphone consent)
    EnableStt,
    /// Disable voice-to-text input
    DisableStt,
    /// Enable text-to-voice spoken responses
    EnableTts,
    /// Disable text-to-voice spoken responses
    DisableTts,
    /// Enable local wake-word detection independently of desktop action permissions
    EnableWake,
    /// Disable local wake-word detection
    DisableWake,
    /// Configure the local wake phrase (default: "Hey Forge")
    SetWakePhrase {
        /// Wake phrase text
        phrase: String,
    },
    /// Mute microphone capture immediately
    Mute,
    /// Unmute microphone capture
    Unmute,
    /// Probe local audio capture, STT, and TTS backend availability
    Capabilities,
    /// Speak text using gateway `lfm3-audio-2b` TTS (falling back to local TTS if unavailable)
    Speak {
        /// Text to synthesize
        text: String,
        /// Optional path to write the synthesized WAV file instead of playing and discarding it
        #[arg(long)]
        output: Option<PathBuf>,
        /// Require the gateway `lfm3-audio-2b` TTS endpoint (do not fall back to local TTS)
        #[arg(long, default_value_t = false)]
        gateway_only: bool,
    },
    /// Transcribe a WAV audio file via the gateway `lfm3-audio-2b` STT endpoint (requires STT enabled)
    Transcribe {
        /// Path to a WAV audio file (<= 10 MiB)
        path: PathBuf,
        /// Optional language hint (e.g. English)
        #[arg(long)]
        language: Option<String>,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum McpCommand {
    /// List registered external MCP servers
    List,
    /// Register a stdio-based external MCP server (e.g. npx @modelcontextprotocol/server-slack)
    AddStdio {
        /// Unique server name (e.g. slack)
        name: String,
        /// Executable command to launch the MCP server
        command: String,
        /// Arguments passed to the MCP server command
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Register an HTTP(S)-based external MCP server
    AddHttp {
        /// Unique server name
        name: String,
        /// HTTP (loopback) or HTTPS endpoint URL
        url: String,
    },
    /// Remove a registered MCP server
    Remove {
        /// Registered server name
        name: String,
    },
    /// Connect to a registered MCP server and list its available tools
    Tools {
        /// Registered server name
        name: String,
    },
    /// Invoke a tool on a registered MCP server (governed by mcp.call policy)
    Call {
        /// Registered server name
        server: String,
        /// Tool name exposed by the MCP server
        tool: String,
        /// JSON object of tool arguments
        #[arg(default_value = "{}")]
        args: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayMemoryMode {
    #[default]
    Off,
    Auto,
    ReadOnly,
    SessionOnly,
}

impl GatewayMemoryMode {
    pub fn as_header_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::ReadOnly => "read_only",
            Self::SessionOnly => "session_only",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "auto" => Ok(Self::Auto),
            "read_only" => Ok(Self::ReadOnly),
            "session_only" => Ok(Self::SessionOnly),
            other => anyhow::bail!(
                "Invalid FORGEOS_MEMORY_MODE '{other}' (expected off, auto, read_only, or session_only)"
            ),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GatewayIdentity {
    pub app_id: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub memory_mode: GatewayMemoryMode,
    pub session_ttl_hours: Option<u32>,
}

impl GatewayIdentity {
    pub fn from_env() -> Result<Self> {
        let app_id = read_optional_env("FORGEOS_APP_ID")?;
        let user_id = read_optional_env("FORGEOS_USER_ID")?;
        let session_id = read_optional_env("FORGEOS_SESSION_ID")?;
        let memory_mode = match read_optional_env("FORGEOS_MEMORY_MODE")? {
            Some(raw) => GatewayMemoryMode::parse(&raw)?,
            None => GatewayMemoryMode::Off,
        };
        let session_ttl_hours = match read_optional_env("FORGEOS_SESSION_TTL_HOURS")? {
            Some(raw) => Some(
                raw.parse::<u32>()
                    .context("FORGEOS_SESSION_TTL_HOURS must be a positive integer")?,
            ),
            None => None,
        };
        Ok(Self {
            app_id,
            user_id,
            session_id,
            memory_mode,
            session_ttl_hours,
        })
    }
}

fn read_optional_env(key: &str) -> Result<Option<String>> {
    match env::var(key) {
        Ok(v) if v.trim().is_empty() => Ok(None),
        Ok(v) => Ok(Some(v.trim().to_owned())),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(err) => Err(err).with_context(|| format!("{key} is not valid Unicode")),
    }
}

#[derive(Clone, Debug)]
pub struct GeminiSettings {
    pub base_url: Url,
    pub model: String,
    pub api_key: String,
}

impl GeminiSettings {
    pub fn from_values(base_url: &str, model: &str, api_key: String) -> Result<Self> {
        let parsed_url = validate_gemini_base_url(base_url)?;
        if model.trim().is_empty() {
            anyhow::bail!("GEMINI_MODEL must not be empty");
        }
        if api_key.trim().is_empty() {
            anyhow::bail!("GEMINI_API_KEY must not be empty");
        }
        Ok(Self {
            base_url: parsed_url,
            model: model.trim().to_owned(),
            api_key: api_key.trim().to_owned(),
        })
    }
}

#[derive(Clone, Debug)]
pub enum ResolvedModelConfig {
    Local(Settings),
    Gemini(GeminiSettings),
}

impl ResolvedModelConfig {
    pub fn resolve(
        selection: ModelProviderSelection,
        llama_url: &str,
        llama_model: &str,
        gemini_base_url: &str,
        gemini_model: &str,
    ) -> Result<Self> {
        let gemini_api_key = read_optional_env("GEMINI_API_KEY")?;
        Self::resolve_with_gemini_key(
            selection,
            llama_url,
            llama_model,
            gemini_base_url,
            gemini_model,
            gemini_api_key,
        )
    }

    pub fn resolve_with_gemini_key(
        selection: ModelProviderSelection,
        llama_url: &str,
        llama_model: &str,
        gemini_base_url: &str,
        gemini_model: &str,
        gemini_api_key: Option<String>,
    ) -> Result<Self> {
        match selection {
            ModelProviderSelection::Local => Ok(Self::Local(Settings::from_values(
                llama_url,
                llama_model,
            )?)),
            ModelProviderSelection::Gemini => {
                let api_key = gemini_api_key.context(
                    "MODEL_PROVIDER is set to 'gemini', but GEMINI_API_KEY is not set",
                )?;
                Ok(Self::Gemini(GeminiSettings::from_values(
                    gemini_base_url,
                    gemini_model,
                    api_key,
                )?))
            }
            ModelProviderSelection::Auto => {
                if let Some(api_key) = gemini_api_key {
                    Ok(Self::Gemini(GeminiSettings::from_values(
                        gemini_base_url,
                        gemini_model,
                        api_key,
                    )?))
                } else {
                    Ok(Self::Local(Settings::from_values(llama_url, llama_model)?))
                }
            }
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Self::Local(s) => s.model.clone(),
            Self::Gemini(g) => format!("gemini:{}", g.model),
        }
    }

    /// Clone this resolved configuration while optionally overriding the model name
    /// (used for `SUPERVISOR_MODEL` / `SUBAGENT_MODEL`).
    pub fn with_model_override(&self, model_override: Option<&str>) -> Self {
        let trimmed = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (self, trimmed) {
            (Self::Local(s), Some(m)) => {
                let mut copy = s.clone();
                copy.model = m.to_owned();
                Self::Local(copy)
            }
            (Self::Gemini(g), Some(m)) => {
                let mut copy = g.clone();
                copy.model = m.to_owned();
                Self::Gemini(copy)
            }
            _ => self.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrchestratorConfig {
    pub enabled: bool,
    pub max_concurrency: usize,
    pub supervisor_model_override: Option<String>,
    pub subagent_model_override: Option<String>,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_concurrency: 2,
            supervisor_model_override: None,
            subagent_model_override: None,
        }
    }
}

impl OrchestratorConfig {
    pub fn from_env() -> Self {
        let enabled = match env::var("FORGEOS_ORCHESTRATOR") {
            Ok(v) => {
                let t = v.trim().to_ascii_lowercase();
                !matches!(t.as_str(), "0" | "false" | "off" | "no" | "disabled")
            }
            Err(_) => true,
        };
        let max_concurrency = env::var("FORGEOS_SUBAGENT_CONCURRENCY")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 4))
            .unwrap_or(2);
        let supervisor_model_override = read_optional_env("SUPERVISOR_MODEL").ok().flatten();
        let subagent_model_override = read_optional_env("SUBAGENT_MODEL").ok().flatten();
        Self {
            enabled,
            max_concurrency,
            supervisor_model_override,
            subagent_model_override,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub base_url: Url,
    pub model: String,
    pub api_key: Option<String>,
    pub gateway: GatewayIdentity,
}

impl Settings {
    pub fn from_values(llama_url: &str, model: &str) -> Result<Self> {
        let base_url = validate_base_url(llama_url)?;
        let api_key = match env::var("API_KEY") {
            Ok(value) if value.trim().is_empty() => {
                anyhow::bail!("API_KEY is set but empty; unset it or provide a value")
            }
            Ok(value) => Some(value),
            Err(env::VarError::NotPresent) => None,
            Err(error) => return Err(error).context("API_KEY is not valid Unicode"),
        };

        if model.trim().is_empty() {
            anyhow::bail!("LLAMA_MODEL must not be empty");
        }

        let gateway = GatewayIdentity::from_env()?;

        Ok(Self {
            base_url,
            model: model.to_owned(),
            api_key,
            gateway,
        })
    }
}

pub fn is_local_model_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("host.docker.internal")
        || matches!(host.parse::<IpAddr>(), Ok(address) if address.is_loopback())
}

fn validate_base_url(raw_url: &str) -> Result<Url> {
    let mut url =
        Url::parse(raw_url).context("LLAMA_BASE_URL must be an absolute HTTP or HTTPS URL")?;

    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        anyhow::bail!(
            "LLAMA_BASE_URL must be an HTTP(S) URL without embedded credentials, query, or fragment"
        );
    }

    let host = url.host_str().unwrap_or_default();
    if url.scheme() == "http" && !is_local_model_host(host) {
        anyhow::bail!("Use HTTPS for a non-loopback LLAMA_BASE_URL");
    }

    let path = url.path().trim_end_matches('/').to_owned();
    if !path.is_empty() {
        url.set_path(&path);
    }
    Ok(url)
}

fn validate_gemini_base_url(raw_url: &str) -> Result<Url> {
    let mut url =
        Url::parse(raw_url).context("GEMINI_BASE_URL must be an absolute HTTP or HTTPS URL")?;

    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        anyhow::bail!(
            "GEMINI_BASE_URL must be an HTTP(S) URL without embedded credentials, query, or fragment"
        );
    }

    let host = url.host_str().unwrap_or_default();
    if url.scheme() == "http" && !is_local_model_host(host) {
        anyhow::bail!("Use HTTPS for a non-loopback GEMINI_BASE_URL");
    }

    let path = url.path().trim_end_matches('/').to_owned();
    if !path.is_empty() {
        url.set_path(&path);
    }
    Ok(url)
}

pub fn load_dotenv() -> Result<()> {
    if Path::new(".env").exists() {
        dotenvy::from_path(".env").context("Could not load .env")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_http_loopback_model_server() {
        assert!(validate_base_url("http://127.0.0.1:8080").is_ok());
        assert!(validate_base_url("http://localhost:8080").is_ok());
        assert!(validate_base_url("http://host.docker.internal:8080").is_ok());
    }

    #[test]
    fn requires_https_for_non_loopback_model_server() {
        assert!(validate_base_url("http://192.0.2.10:8080").is_err());
        assert!(validate_base_url("https://models.example/v1").is_ok());
    }

    #[test]
    fn rejects_urls_with_embedded_credentials_or_query() {
        assert!(validate_base_url("http://user:secret@localhost:8080").is_err());
        assert!(validate_base_url("http://localhost:8080?token=secret").is_err());
    }

    #[test]
    fn preserves_base_path_for_gateway_endpoints() {
        let url = validate_base_url("http://localhost:8080/model-gateway/").unwrap();
        assert_eq!(url.path(), "/model-gateway");
    }

    #[test]
    fn parses_gateway_memory_modes_and_defaults_to_off() {
        assert_eq!(GatewayMemoryMode::default(), GatewayMemoryMode::Off);
        assert_eq!(GatewayMemoryMode::parse("auto").unwrap(), GatewayMemoryMode::Auto);
        assert_eq!(
            GatewayMemoryMode::parse("read_only").unwrap(),
            GatewayMemoryMode::ReadOnly
        );
        assert_eq!(
            GatewayMemoryMode::parse("session_only").unwrap(),
            GatewayMemoryMode::SessionOnly
        );
        assert!(GatewayMemoryMode::parse("invalid").is_err());
    }

    #[test]
    fn resolves_provider_with_backward_compatibility() {
        // Auto without GEMINI_API_KEY falls back to local.
        let local = ResolvedModelConfig::resolve_with_gemini_key(
            ModelProviderSelection::Auto,
            "http://127.0.0.1:8080",
            "general-assistant",
            "https://generativelanguage.googleapis.com",
            "gemini-4-hydrogen",
            None,
        )
        .unwrap();
        assert!(matches!(local, ResolvedModelConfig::Local(_)));
        assert_eq!(local.display_label(), "general-assistant");

        // Auto with GEMINI_API_KEY selects Gemini.
        let gem = ResolvedModelConfig::resolve_with_gemini_key(
            ModelProviderSelection::Auto,
            "http://127.0.0.1:8080",
            "general-assistant",
            "https://generativelanguage.googleapis.com",
            "gemini-4-hydrogen",
            Some("AQ.test-key".to_owned()),
        )
        .unwrap();
        assert!(matches!(gem, ResolvedModelConfig::Gemini(_)));
        assert_eq!(gem.display_label(), "gemini:gemini-4-hydrogen");

        // Explicit local ignores GEMINI_API_KEY.
        let forced_local = ResolvedModelConfig::resolve_with_gemini_key(
            ModelProviderSelection::Local,
            "http://127.0.0.1:8080",
            "general-assistant",
            "https://generativelanguage.googleapis.com",
            "gemini-4-hydrogen",
            Some("AQ.test-key".to_owned()),
        )
        .unwrap();
        assert!(matches!(forced_local, ResolvedModelConfig::Local(_)));

        // Explicit gemini without GEMINI_API_KEY errors clearly.
        assert!(ResolvedModelConfig::resolve_with_gemini_key(
            ModelProviderSelection::Gemini,
            "http://127.0.0.1:8080",
            "general-assistant",
            "https://generativelanguage.googleapis.com",
            "gemini-4-hydrogen",
            None,
        )
        .is_err());
    }
}
