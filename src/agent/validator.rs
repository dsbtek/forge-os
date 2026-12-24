use anyhow::{bail, Context, Result};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    agent::surfaces::{validate_fetch_url, validate_shell_command},
    desktop::{validate_element_ref, validate_key_chord, LaunchTarget, ScrollDirection},
    model::protocol::{RawToolCall, ToolDefinition},
    policy::tool_config::ToolId,
};

const MAX_URL_BYTES: usize = 2048;
const MAX_PATH_BYTES: usize = 256;
const MAX_WORKSPACE_CONTENT_BYTES: usize = 64 * 1024;
const MAX_UI_TEXT_BYTES: usize = 4096;
const MAX_SELECT_OPTION_BYTES: usize = 256;
const MAX_QUESTION_BYTES: usize = 512;
const MAX_MCP_ARGS_BYTES: usize = 16 * 1024;
const MAX_SUMMARY_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ValidatedToolCall {
    AppLaunch { application: LaunchTarget },
    AppAttach { application: LaunchTarget },
    UiObserve { application: LaunchTarget },
    UiSnapshot { application: LaunchTarget },
    UiClick {
        application: LaunchTarget,
        element_ref: String,
    },
    UiType {
        application: LaunchTarget,
        element_ref: String,
        text: String,
    },
    UiKey {
        application: LaunchTarget,
        key: String,
    },
    UiScroll {
        application: LaunchTarget,
        direction: ScrollDirection,
        amount: u8,
    },
    UiSelect {
        application: LaunchTarget,
        element_ref: String,
        option: String,
    },
    UiFocus {
        application: LaunchTarget,
        element_ref: String,
    },
    UiScreenshot { application: LaunchTarget },
    BrowserNavigate { url: String },
    WorkspaceRead { path: String },
    WorkspaceWrite { path: String, content: String },
    FsMove {
        source: String,
        destination: String,
        dry_run: bool,
    },
    ShellRun {
        program: String,
        args: Vec<String>,
        timeout_secs: u64,
    },
    NetFetch { url: String },
    McpCall {
        server: String,
        tool: String,
        args: serde_json::Value,
    },
    SkillReadReference { skill: String, reference: String },
    RecipeRun {
        skill: String,
        recipe: String,
        url: Option<String>,
    },
    TaskAskUser {
        question: String,
        reason: String,
    },
    TaskComplete { summary: String },
}

impl ValidatedToolCall {
    pub fn primitive_name(&self) -> &'static str {
        match self {
            Self::AppLaunch { .. } => "app.launch",
            Self::AppAttach { .. } => "app.attach",
            Self::UiObserve { .. } => "ui.observe",
            Self::UiSnapshot { .. } => "ui.snapshot",
            Self::UiClick { .. } => "ui.click",
            Self::UiType { .. } => "ui.type",
            Self::UiKey { .. } => "ui.key",
            Self::UiScroll { .. } => "ui.scroll",
            Self::UiSelect { .. } => "ui.select",
            Self::UiFocus { .. } => "ui.focus",
            Self::UiScreenshot { .. } => "ui.screenshot",
            Self::BrowserNavigate { .. } => "browser.navigate",
            Self::WorkspaceRead { .. } => "workspace.read",
            Self::WorkspaceWrite { .. } => "workspace.write",
            Self::FsMove { .. } => "fs.move",
            Self::ShellRun { .. } => "shell.run",
            Self::NetFetch { .. } => "net.fetch",
            Self::McpCall { .. } => "mcp.call",
            Self::SkillReadReference { .. } => "skill.read_reference",
            Self::RecipeRun { .. } => "recipe.run",
            Self::TaskAskUser { .. } => "task.ask_user",
            Self::TaskComplete { .. } => "task.complete",
        }
    }

    pub fn tool_id(&self) -> Option<ToolId> {
        match self {
            Self::AppLaunch { .. } | Self::AppAttach { .. } => Some(ToolId::AppLaunch),
            Self::UiObserve { .. } | Self::UiSnapshot { .. } => Some(ToolId::UiObserve),
            Self::UiClick { .. }
            | Self::UiScroll { .. }
            | Self::UiSelect { .. }
            | Self::UiFocus { .. } => Some(ToolId::UiActivate),
            Self::UiType { .. } | Self::UiKey { .. } => Some(ToolId::UiTypeText),
            Self::UiScreenshot { .. } => Some(ToolId::UiScreenshot),
            Self::BrowserNavigate { .. } => Some(ToolId::BrowserNavigate),
            Self::WorkspaceRead { .. } => Some(ToolId::WorkspaceRead),
            Self::WorkspaceWrite { .. } => Some(ToolId::WorkspaceWrite),
            Self::FsMove { .. } => Some(ToolId::FsMove),
            Self::ShellRun { .. } => Some(ToolId::ShellRun),
            Self::NetFetch { .. } => Some(ToolId::NetFetch),
            Self::McpCall { .. } => Some(ToolId::McpCall),
            Self::SkillReadReference { .. }
            | Self::RecipeRun { .. }
            | Self::TaskAskUser { .. }
            | Self::TaskComplete { .. } => None,
        }
    }

    pub fn risk_level(&self) -> RiskLevel {
        match self {
            Self::AppAttach { .. }
            | Self::UiObserve { .. }
            | Self::UiSnapshot { .. }
            | Self::UiScroll { .. }
            | Self::UiFocus { .. }
            | Self::WorkspaceRead { .. }
            | Self::NetFetch { .. }
            | Self::SkillReadReference { .. }
            | Self::TaskAskUser { .. }
            | Self::TaskComplete { .. } => RiskLevel::Low,
            Self::AppLaunch { .. }
            | Self::UiClick { .. }
            | Self::UiType { .. }
            | Self::UiKey { .. }
            | Self::UiSelect { .. }
            | Self::UiScreenshot { .. }
            | Self::BrowserNavigate { .. }
            | Self::WorkspaceWrite { .. }
            | Self::McpCall { .. }
            | Self::RecipeRun { .. } => RiskLevel::Medium,
            Self::FsMove { .. } | Self::ShellRun { .. } => RiskLevel::High,
        }
    }

    /// Short, sanitized description safe for audit/approval prompts (no secrets or raw file payloads).
    pub fn sanitized_summary(&self) -> String {
        match self {
            Self::AppLaunch { application } => format!("app.launch({application:?})"),
            Self::AppAttach { application } => format!("app.attach({application:?})"),
            Self::UiObserve { application } => format!("ui.observe({application:?})"),
            Self::UiSnapshot { application } => format!("ui.snapshot({application:?})"),
            Self::UiClick {
                application,
                element_ref,
            } => format!("ui.click({application:?}, {element_ref})"),
            Self::UiType {
                application,
                element_ref,
                text,
            } => format!("ui.type({application:?}, {element_ref}, bytes={})", text.len()),
            Self::UiKey { application, key } => format!("ui.key({application:?}, {key})"),
            Self::UiScroll {
                application,
                direction,
                amount,
            } => format!("ui.scroll({application:?}, {direction:?}, {amount})"),
            Self::UiSelect {
                application,
                element_ref,
                ..
            } => format!("ui.select({application:?}, {element_ref})"),
            Self::UiFocus {
                application,
                element_ref,
            } => format!("ui.focus({application:?}, {element_ref})"),
            Self::UiScreenshot { application } => format!("ui.screenshot({application:?})"),
            Self::BrowserNavigate { url } => {
                let scheme = Url::parse(url)
                    .ok()
                    .map(|u| u.scheme().to_owned())
                    .unwrap_or_else(|| "unknown".to_owned());
                format!("browser.navigate(scheme={scheme})")
            }
            Self::WorkspaceRead { path } => format!("workspace.read({path})"),
            Self::WorkspaceWrite { path, content } => {
                format!("workspace.write({path}, bytes={})", content.len())
            }
            Self::FsMove {
                source,
                destination,
                dry_run,
            } => format!("fs.move({source} -> {destination}, dry_run={dry_run})"),
            Self::ShellRun { program, args, .. } => {
                format!("shell.run({program}, argc={})", args.len())
            }
            Self::NetFetch { url } => {
                let host = Url::parse(url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned());
                format!("net.fetch(host={host})")
            }
            Self::McpCall { server, tool, .. } => format!("mcp.call({server}/{tool})"),
            Self::SkillReadReference { skill, reference } => {
                format!("skill.read_reference({skill}/{reference})")
            }
            Self::RecipeRun { skill, recipe, .. } => {
                format!("recipe.run({skill}/{recipe})")
            }
            Self::TaskAskUser { question, .. } => {
                format!("task.ask_user(question_bytes={})", question.len())
            }
            Self::TaskComplete { summary } => {
                format!("task.complete(summary_bytes={})", summary.len())
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppTargetArgs {
    application: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ElementRefArgs {
    application: String,
    element_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiTypeArgs {
    application: String,
    element_ref: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiKeyArgs {
    application: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiScrollArgs {
    application: String,
    direction: ScrollDirection,
    amount: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiSelectArgs {
    application: String,
    element_ref: String,
    option: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserNavigateArgs {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceReadArgs {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceWriteArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FsMoveArgs {
    source: String,
    destination: String,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellRunArgs {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default = "default_shell_timeout")]
    timeout_secs: u64,
}

fn default_shell_timeout() -> u64 {
    15
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NetFetchArgs {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpCallArgs {
    server: String,
    tool: String,
    #[serde(default = "default_empty_obj")]
    args: serde_json::Value,
}

fn default_empty_obj() -> serde_json::Value {
    json!({})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillReadReferenceArgs {
    skill: String,
    reference: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeRunArgs {
    skill: String,
    recipe: String,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskAskUserArgs {
    question: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskCompleteArgs {
    summary: String,
}

pub fn catalog_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition::function(
            "app.launch",
            "Launch an allow-listed desktop application (firefox or libreoffice-writer).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": {
                        "type": "string",
                        "enum": ["firefox", "libreoffice-writer"]
                    }
                }
            }),
        ),
        ToolDefinition::function(
            "app.attach",
            "Attach to an already-running allow-listed desktop application and inspect its active window title.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": {
                        "type": "string",
                        "enum": ["firefox", "libreoffice-writer"]
                    }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.snapshot",
            "Capture a bounded accessibility snapshot with opaque element references (e.g. s1:e4) for generic UI actions.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": {
                        "type": "string",
                        "enum": ["firefox", "libreoffice-writer"]
                    }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.click",
            "Click an element referenced from the latest ui.snapshot of the target application.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string", "maxLength": 32 }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.type",
            "Type reviewed text (<= 4 KiB) into an editable element referenced from the latest ui.snapshot.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref", "text"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string", "maxLength": 32 },
                    "text": { "type": "string", "maxLength": MAX_UI_TEXT_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.key",
            "Send an allow-listed key or shortcut (e.g. Return, Escape, Ctrl+s) to the active target window.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "key"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "key": { "type": "string", "maxLength": 32 }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.scroll",
            "Scroll the active target window in a direction (up/down/left/right) by 1..=10 steps.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "direction", "amount"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "amount": { "type": "integer", "minimum": 1, "maximum": 10 }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.select",
            "Select a named option inside a selectable element from the latest ui.snapshot.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref", "option"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string", "maxLength": 32 },
                    "option": { "type": "string", "maxLength": MAX_SELECT_OPTION_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.focus",
            "Focus an element referenced from the latest ui.snapshot.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string", "maxLength": 32 }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.screenshot",
            "Opt-in vision fallback: capture a local screenshot of the active target window (disabled by default).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] }
                }
            }),
        ),
        ToolDefinition::function(
            "ui.observe",
            "Read a bounded, read-only accessibility tree from an allow-listed app's active window.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": {
                        "type": "string",
                        "enum": ["firefox", "libreoffice-writer"]
                    }
                }
            }),
        ),
        ToolDefinition::function(
            "browser.navigate",
            "Open a validated HTTP(S) URL in Firefox.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": {
                    "url": { "type": "string", "maxLength": MAX_URL_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "workspace.read",
            "Read a UTF-8 text file from the current workspace directory (relative path, <= 64 KiB).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "maxLength": MAX_PATH_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "workspace.write",
            "Create a new UTF-8 file directly in the workspace root (<= 64 KiB, refuses overwrite).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string", "maxLength": MAX_PATH_BYTES },
                    "content": { "type": "string", "maxLength": MAX_WORKSPACE_CONTENT_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "fs.move",
            "Move a regular file inside the workspace without overwriting existing files (supports dry_run).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["source", "destination"],
                "properties": {
                    "source": { "type": "string", "maxLength": MAX_PATH_BYTES },
                    "destination": { "type": "string", "maxLength": MAX_PATH_BYTES },
                    "dry_run": { "type": "boolean" }
                }
            }),
        ),
        ToolDefinition::function(
            "shell.run",
            "Run an allow-listed sandboxed command profile (ls, pwd, uname, wc, read-only git, cargo check/test).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["program"],
                "properties": {
                    "program": { "type": "string", "maxLength": 32 },
                    "args": { "type": "array", "items": { "type": "string", "maxLength": 256 }, "maxItems": 16 },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 30 }
                }
            }),
        ),
        ToolDefinition::function(
            "net.fetch",
            "Read-only HTTPS GET fetch (no redirects, <= 32 KiB, treated as untrusted content).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": {
                    "url": { "type": "string", "maxLength": MAX_URL_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "mcp.call",
            "Invoke a tool on a registered external MCP server under mcp.call policy.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["server", "tool"],
                "properties": {
                    "server": { "type": "string", "maxLength": 64 },
                    "tool": { "type": "string", "maxLength": 128 },
                    "args": { "type": "object" }
                }
            }),
        ),
        ToolDefinition::function(
            "skill.read_reference",
            "Read a reference note from a selected skill's references/ directory on demand.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["skill", "reference"],
                "properties": {
                    "skill": { "type": "string", "maxLength": 64 },
                    "reference": { "type": "string", "maxLength": 128 }
                }
            }),
        ),
        ToolDefinition::function(
            "recipe.run",
            "Run a deterministic v1 JSON recipe from a selected skill's recipes/ directory under tool policy.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["skill", "recipe"],
                "properties": {
                    "skill": { "type": "string", "maxLength": 64 },
                    "recipe": { "type": "string", "maxLength": 128 },
                    "url": { "type": "string", "maxLength": MAX_URL_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "task.ask_user",
            "Pause and ask the user for clarification or guidance when the UI diverges from expectations.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["question", "reason"],
                "properties": {
                    "question": { "type": "string", "maxLength": MAX_QUESTION_BYTES },
                    "reason": { "type": "string", "maxLength": MAX_QUESTION_BYTES }
                }
            }),
        ),
        ToolDefinition::function(
            "task.complete",
            "Signal that the task is complete and provide a concise summary for verification.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["summary"],
                "properties": {
                    "summary": { "type": "string", "maxLength": MAX_SUMMARY_BYTES }
                }
            }),
        ),
    ]
}

/// Strictly validate a model-proposed tool call before policy evaluation.
pub fn validate_tool_call(raw: &RawToolCall) -> Result<ValidatedToolCall> {
    let name = raw.function.name.trim();
    if name.is_empty() {
        bail!("Tool call has an empty primitive name");
    }

    match name {
        "app.launch" => {
            let args: AppTargetArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            Ok(ValidatedToolCall::AppLaunch { application })
        }
        "app.attach" => {
            let args: AppTargetArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            Ok(ValidatedToolCall::AppAttach { application })
        }
        "ui.snapshot" => {
            let args: AppTargetArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            Ok(ValidatedToolCall::UiSnapshot { application })
        }
        "ui.click" => {
            let args: ElementRefArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            validate_element_ref(&args.element_ref)?;
            Ok(ValidatedToolCall::UiClick {
                application,
                element_ref: args.element_ref,
            })
        }
        "ui.type" => {
            let args: UiTypeArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            validate_element_ref(&args.element_ref)?;
            if args.text.is_empty() || args.text.len() > MAX_UI_TEXT_BYTES {
                bail!("ui.type text must be between 1 and {MAX_UI_TEXT_BYTES} bytes");
            }
            Ok(ValidatedToolCall::UiType {
                application,
                element_ref: args.element_ref,
                text: args.text,
            })
        }
        "ui.key" => {
            let args: UiKeyArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            validate_key_chord(&args.key)?;
            Ok(ValidatedToolCall::UiKey {
                application,
                key: args.key,
            })
        }
        "ui.scroll" => {
            let args: UiScrollArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            if !(1..=10).contains(&args.amount) {
                bail!("ui.scroll amount must be between 1 and 10");
            }
            Ok(ValidatedToolCall::UiScroll {
                application,
                direction: args.direction,
                amount: args.amount,
            })
        }
        "ui.select" => {
            let args: UiSelectArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            validate_element_ref(&args.element_ref)?;
            if args.option.trim().is_empty() || args.option.len() > MAX_SELECT_OPTION_BYTES {
                bail!("ui.select option must be between 1 and {MAX_SELECT_OPTION_BYTES} bytes");
            }
            Ok(ValidatedToolCall::UiSelect {
                application,
                element_ref: args.element_ref,
                option: args.option,
            })
        }
        "ui.focus" => {
            let args: ElementRefArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            validate_element_ref(&args.element_ref)?;
            Ok(ValidatedToolCall::UiFocus {
                application,
                element_ref: args.element_ref,
            })
        }
        "ui.screenshot" => {
            let args: AppTargetArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            Ok(ValidatedToolCall::UiScreenshot { application })
        }
        "ui.observe" => {
            let args: AppTargetArgs = parse_args(name, &raw.function.arguments)?;
            let application = parse_launch_target(&args.application)?;
            Ok(ValidatedToolCall::UiObserve { application })
        }
        "browser.navigate" => {
            let args: BrowserNavigateArgs = parse_args(name, &raw.function.arguments)?;
            let url = validate_http_url(&args.url)?;
            Ok(ValidatedToolCall::BrowserNavigate { url })
        }
        "workspace.read" => {
            let args: WorkspaceReadArgs = parse_args(name, &raw.function.arguments)?;
            validate_relative_path(&args.path, false)?;
            Ok(ValidatedToolCall::WorkspaceRead { path: args.path })
        }
        "workspace.write" => {
            let args: WorkspaceWriteArgs = parse_args(name, &raw.function.arguments)?;
            validate_relative_path(&args.path, true)?;
            if args.content.len() > MAX_WORKSPACE_CONTENT_BYTES {
                bail!(
                    "workspace.write content exceeds the {MAX_WORKSPACE_CONTENT_BYTES}-byte limit"
                );
            }
            Ok(ValidatedToolCall::WorkspaceWrite {
                path: args.path,
                content: args.content,
            })
        }
        "fs.move" => {
            let args: FsMoveArgs = parse_args(name, &raw.function.arguments)?;
            validate_relative_path(&args.source, false)?;
            validate_relative_path(&args.destination, false)?;
            Ok(ValidatedToolCall::FsMove {
                source: args.source,
                destination: args.destination,
                dry_run: args.dry_run,
            })
        }
        "shell.run" => {
            let args: ShellRunArgs = parse_args(name, &raw.function.arguments)?;
            validate_shell_command(&args.program, &args.args)?;
            Ok(ValidatedToolCall::ShellRun {
                program: args.program,
                args: args.args,
                timeout_secs: args.timeout_secs.clamp(1, 30),
            })
        }
        "net.fetch" => {
            let args: NetFetchArgs = parse_args(name, &raw.function.arguments)?;
            let parsed = validate_fetch_url(&args.url)?;
            Ok(ValidatedToolCall::NetFetch {
                url: parsed.to_string(),
            })
        }
        "mcp.call" => {
            let args: McpCallArgs = parse_args(name, &raw.function.arguments)?;
            if args.server.trim().is_empty() || args.server.len() > 64 {
                bail!("mcp.call server name must be between 1 and 64 bytes");
            }
            if args.tool.trim().is_empty() || args.tool.len() > 128 {
                bail!("mcp.call tool name must be between 1 and 128 bytes");
            }
            if !args.args.is_object() {
                bail!("mcp.call args must be a JSON object");
            }
            if serde_json::to_vec(&args.args)?.len() > MAX_MCP_ARGS_BYTES {
                bail!("mcp.call args exceed {MAX_MCP_ARGS_BYTES}-byte limit");
            }
            Ok(ValidatedToolCall::McpCall {
                server: args.server,
                tool: args.tool,
                args: args.args,
            })
        }
        "skill.read_reference" => {
            let args: SkillReadReferenceArgs = parse_args(name, &raw.function.arguments)?;
            validate_relative_path(&args.skill, true)?;
            validate_relative_path(&args.reference, true)?;
            Ok(ValidatedToolCall::SkillReadReference {
                skill: args.skill,
                reference: args.reference,
            })
        }
        "recipe.run" => {
            let args: RecipeRunArgs = parse_args(name, &raw.function.arguments)?;
            validate_relative_path(&args.skill, true)?;
            validate_relative_path(&args.recipe, true)?;
            if !args.recipe.ends_with(".json") {
                bail!("recipe.run requires a .json recipe filename");
            }
            let url = match args.url {
                Some(raw_url) => Some(validate_http_url(&raw_url)?),
                None => None,
            };
            Ok(ValidatedToolCall::RecipeRun {
                skill: args.skill,
                recipe: args.recipe,
                url,
            })
        }
        "task.ask_user" => {
            let args: TaskAskUserArgs = parse_args(name, &raw.function.arguments)?;
            let question = args.question.trim().to_owned();
            let reason = args.reason.trim().to_owned();
            if question.is_empty() || question.len() > MAX_QUESTION_BYTES {
                bail!("task.ask_user question must be between 1 and {MAX_QUESTION_BYTES} bytes");
            }
            if reason.is_empty() || reason.len() > MAX_QUESTION_BYTES {
                bail!("task.ask_user reason must be between 1 and {MAX_QUESTION_BYTES} bytes");
            }
            Ok(ValidatedToolCall::TaskAskUser { question, reason })
        }
        "task.complete" => {
            let args: TaskCompleteArgs = parse_args(name, &raw.function.arguments)?;
            let summary = args.summary.trim().to_owned();
            if summary.is_empty() {
                bail!("task.complete summary must not be empty");
            }
            if summary.len() > MAX_SUMMARY_BYTES {
                bail!("task.complete summary exceeds the {MAX_SUMMARY_BYTES}-byte limit");
            }
            Ok(ValidatedToolCall::TaskComplete { summary })
        }
        unknown => {
            bail!("Unknown or unsupported tool primitive '{unknown}'")
        }
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(name: &str, raw_json: &str) -> Result<T> {
    if raw_json.len() > MAX_WORKSPACE_CONTENT_BYTES + 1024 {
        bail!("Arguments for tool '{name}' exceed maximum payload size");
    }
    serde_json::from_str(raw_json)
        .with_context(|| format!("Invalid arguments for tool primitive '{name}'"))
}

fn parse_launch_target(raw: &str) -> Result<LaunchTarget> {
    match raw {
        "firefox" => Ok(LaunchTarget::Firefox),
        "libreoffice-writer" | "writer" => Ok(LaunchTarget::Writer),
        other => bail!("Unsupported application target '{other}'"),
    }
}

fn validate_http_url(raw: &str) -> Result<String> {
    if raw.len() > MAX_URL_BYTES {
        bail!("URL exceeds the {MAX_URL_BYTES}-byte limit");
    }
    let parsed = Url::parse(raw).context("URL must be a valid absolute HTTP(S) URL")?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        bail!("URL must be HTTP(S) with a host and no embedded credentials");
    }
    Ok(parsed.to_string())
}

fn validate_relative_path(path: &str, root_file_only: bool) -> Result<()> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        bail!("Workspace path must be between 1 and {MAX_PATH_BYTES} bytes");
    }
    if path.starts_with('/') || path.starts_with('\\') || path.contains('\0') {
        bail!("Workspace path must be a relative path without null bytes");
    }
    if path.split(['/', '\\']).any(|seg| seg == ".." || seg.is_empty()) {
        bail!("Workspace path must not traverse parent directories or contain empty segments");
    }
    if root_file_only && (path.contains('/') || path.contains('\\')) {
        bail!("workspace.write only permits creating files directly in the workspace root");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::model::protocol::{RawFunctionCall, RawToolCall};

    use super::{validate_tool_call, RiskLevel, ValidatedToolCall};
    use crate::desktop::LaunchTarget;

    fn raw_call(name: &str, args: &str) -> RawToolCall {
        RawToolCall {
            id: "call_1".to_owned(),
            kind: "function".to_owned(),
            function: RawFunctionCall {
                name: name.to_owned(),
                arguments: args.to_owned(),
            },
        }
    }

    #[test]
    fn rejects_unknown_primitive_and_unknown_fields() {
        assert!(validate_tool_call(&raw_call("shell.execute", r#"{"cmd":"rm -rf /"}"#)).is_err());
        assert!(validate_tool_call(&raw_call(
            "app.launch",
            r#"{"application":"firefox","extra":true}"#
        ))
        .is_err());
    }

    #[test]
    fn validates_known_primitives_and_rejects_unsafe_inputs() {
        let launch =
            validate_tool_call(&raw_call("app.launch", r#"{"application":"firefox"}"#)).unwrap();
        assert_eq!(
            launch,
            ValidatedToolCall::AppLaunch {
                application: LaunchTarget::Firefox
            }
        );
        assert_eq!(launch.risk_level(), RiskLevel::Medium);

        assert!(validate_tool_call(&raw_call(
            "browser.navigate",
            r#"{"url":"file:///etc/passwd"}"#
        ))
        .is_err());
        assert!(validate_tool_call(&raw_call(
            "browser.navigate",
            r#"{"url":"https://user:pass@example.com"}"#
        ))
        .is_err());
        assert!(
            validate_tool_call(&raw_call("workspace.read", r#"{"path":"../secret.txt"}"#)).is_err()
        );
        assert!(validate_tool_call(&raw_call(
            "workspace.write",
            r#"{"path":"nested/file.txt","content":"hi"}"#
        ))
        .is_err());
    }

    #[test]
    fn validates_phase3_desktop_primitives_and_bounds() {
        assert!(validate_tool_call(&raw_call(
            "ui.click",
            r#"{"application":"firefox","element_ref":"s1:e3"}"#
        ))
        .is_ok());
        assert!(validate_tool_call(&raw_call(
            "ui.click",
            r#"{"application":"firefox","element_ref":"bad_ref"}"#
        ))
        .is_err());
        assert!(validate_tool_call(&raw_call(
            "ui.scroll",
            r#"{"application":"firefox","direction":"down","amount":3}"#
        ))
        .is_ok());
        assert!(validate_tool_call(&raw_call(
            "ui.scroll",
            r#"{"application":"firefox","direction":"down","amount":50}"#
        ))
        .is_err());
        assert!(validate_tool_call(&raw_call(
            "ui.key",
            r#"{"application":"libreoffice-writer","key":"Ctrl+s"}"#
        ))
        .is_ok());
        assert!(validate_tool_call(&raw_call(
            "ui.key",
            r#"{"application":"libreoffice-writer","key":"Alt+F4"}"#
        ))
        .is_err());
    }
}
