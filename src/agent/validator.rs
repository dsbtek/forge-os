use anyhow::{bail, Context, Result};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    agent::surfaces::{validate_fetch_url, validate_os_command},
    desktop::{
        input::{
            validate_screen_coords, validate_system_key, MouseButton, MAX_HUMAN_TYPE_BYTES,
        },
        validate_element_ref, validate_key_chord, LaunchTarget, ScrollDirection,
    },
    model::protocol::{RawToolCall, ToolDefinition},
    policy::tool_config::{ToolApprovalMode, ToolId},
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
        command: String,
        working_dir: Option<String>,
        timeout_secs: u64,
    },
    WebSearch {
        query: String,
        max_results: usize,
    },
    NetFetch { url: String },
    InputTypeHuman {
        text: String,
        wpm: u16,
    },
    InputKey {
        key: String,
    },
    InputMouseMove {
        x: i32,
        y: i32,
        duration_ms: u64,
    },
    InputMouseClick {
        button: MouseButton,
        double_click: bool,
        x: Option<i32>,
        y: Option<i32>,
    },
    InputMouseScroll {
        direction: ScrollDirection,
        amount: u8,
    },
    SkillCreateDraft {
        name: String,
        description: String,
        capabilities: Vec<String>,
        when_to_use: String,
        procedure: Vec<String>,
        tips_and_pitfalls: Vec<String>,
        success_criteria: Vec<String>,
        source_urls: Vec<String>,
    },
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
            Self::WebSearch { .. } => "web.search",
            Self::NetFetch { .. } => "net.fetch",
            Self::InputTypeHuman { .. } => "input.type_human",
            Self::InputKey { .. } => "input.key",
            Self::InputMouseMove { .. } => "input.mouse_move",
            Self::InputMouseClick { .. } => "input.mouse_click",
            Self::InputMouseScroll { .. } => "input.mouse_scroll",
            Self::SkillCreateDraft { .. } => "skill.create_draft",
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
            Self::WebSearch { .. } => Some(ToolId::WebSearch),
            Self::NetFetch { .. } => Some(ToolId::NetFetch),
            Self::InputTypeHuman { .. }
            | Self::InputKey { .. }
            | Self::InputMouseMove { .. }
            | Self::InputMouseClick { .. }
            | Self::InputMouseScroll { .. } => Some(ToolId::SystemInput),
            Self::McpCall { .. } => Some(ToolId::McpCall),
            Self::SkillCreateDraft { .. }
            | Self::SkillReadReference { .. }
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
            | Self::WebSearch { .. }
            | Self::NetFetch { .. }
            | Self::InputMouseMove { .. }
            | Self::InputMouseScroll { .. }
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
            | Self::InputTypeHuman { .. }
            | Self::InputKey { .. }
            | Self::InputMouseClick { .. }
            | Self::SkillCreateDraft { .. }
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
            Self::ShellRun {
                command,
                working_dir,
                ..
            } => {
                let preview: String = command.chars().take(120).collect();
                match working_dir {
                    Some(dir) => format!("shell.run(`{preview}` in `{dir}`)"),
                    None => format!("shell.run(`{preview}`)"),
                }
            }
            Self::WebSearch { query, .. } => {
                let preview: String = query.chars().take(80).collect();
                format!("web.search(\"{preview}\")")
            }
            Self::NetFetch { url } => {
                let host = Url::parse(url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned());
                format!("net.fetch(host={host})")
            }
            Self::InputTypeHuman { text, wpm } => {
                format!("input.type_human(bytes={}, wpm={wpm})", text.len())
            }
            Self::InputKey { key } => format!("input.key({key})"),
            Self::InputMouseMove { x, y, .. } => format!("input.mouse_move({x}, {y})"),
            Self::InputMouseClick {
                button,
                double_click,
                x,
                y,
            } => format!(
                "input.mouse_click({}, double={double_click}, pos={x:?},{y:?})",
                button.as_str()
            ),
            Self::InputMouseScroll { direction, amount } => {
                format!("input.mouse_scroll({direction:?}, {amount})")
            }
            Self::SkillCreateDraft { name, .. } => format!("skill.create_draft({name})"),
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
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    working_dir: Option<String>,
    #[serde(default = "default_shell_timeout")]
    timeout_secs: u64,
}

fn default_shell_timeout() -> u64 {
    20
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebSearchArgs {
    query: String,
    #[serde(default = "default_search_results")]
    max_results: usize,
}

fn default_search_results() -> usize {
    5
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputTypeHumanArgs {
    text: String,
    #[serde(default = "default_wpm")]
    wpm: u16,
}

fn default_wpm() -> u16 {
    75
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputKeyArgs {
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputMouseMoveArgs {
    x: i32,
    y: i32,
    #[serde(default = "default_mouse_duration")]
    duration_ms: u64,
}

fn default_mouse_duration() -> u64 {
    280
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputMouseClickArgs {
    #[serde(default = "default_mouse_button")]
    button: String,
    #[serde(default)]
    double_click: bool,
    #[serde(default)]
    x: Option<i32>,
    #[serde(default)]
    y: Option<i32>,
}

fn default_mouse_button() -> String {
    "left".to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputMouseScrollArgs {
    direction: ScrollDirection,
    amount: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillCreateDraftArgs {
    name: String,
    description: String,
    #[serde(default)]
    capabilities: Vec<String>,
    when_to_use: String,
    #[serde(default)]
    procedure: Vec<String>,
    #[serde(default)]
    tips_and_pitfalls: Vec<String>,
    #[serde(default)]
    success_criteria: Vec<String>,
    #[serde(default)]
    source_urls: Vec<String>,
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

/// Return only the tool definitions currently permitted by `policy` (not `Disabled`),
/// plus runtime control tools (`task.complete`, `task.ask_user`) and optional skill tools.
/// Keeping disabled tools out of the prompt both reduces attack surface and keeps prompt
/// token counts small enough for 2048-context local `llama.cpp` models.
/// Select a compact, task-relevant subset of policy-enabled tool definitions so small local
/// models (e.g. 2048-token `llama.cpp` contexts) never overflow context with unrelated schemas.
pub fn select_tools_for_task(
    task: &str,
    policy: &[(ToolId, ToolApprovalMode)],
    has_skill_references: bool,
    has_skill_recipes: bool,
    has_selected_skills: bool,
) -> Vec<ToolDefinition> {
    let lower = task.to_ascii_lowercase();
    let wants_browser = [
        "firefox", "browser", "http://", "https://", "website", "url", "page", "open ",
    ]
    .iter()
    .any(|k| lower.contains(k));
    let wants_desktop = wants_browser
        || ["writer", "libreoffice", "document", "window", "button", "screenshot"]
            .iter()
            .any(|k| lower.contains(k));
    let wants_input = [
        "type", "keyboard", "mouse", "click", "scroll", "press", "cursor", "key",
    ]
    .iter()
    .any(|k| lower.contains(k));
    let wants_web_research = !has_selected_skills
        || [
            "search", "internet", "web", "google", "look up", "lookup", "research", "fetch",
            "skill", "how to",
        ]
        .iter()
        .any(|k| lower.contains(k));
    let wants_files = ["file", "folder", "directory", "read", "write", "move", "save"]
        .iter()
        .any(|k| lower.contains(k));
    let wants_mcp = lower.contains("mcp");

    let all = catalog_tool_definitions_for_policy(policy, has_skill_references, has_skill_recipes);
    all.into_iter()
        .filter(|def| match def.function.name.as_str() {
            // Core always-available tools
            "shell.run" | "task.complete" | "task.ask_user" => true,
            "app.launch" | "browser.navigate" => wants_browser || wants_desktop || !has_selected_skills,
            "app.attach" | "ui.snapshot" | "ui.click" | "ui.type" | "ui.key" | "ui.scroll"
            | "ui.select" | "ui.focus" | "ui.screenshot" => wants_desktop,
            "ui.observe" => false, // ui.snapshot supersedes ui.observe for agent loop
            "input.type_human" | "input.key" | "input.mouse_move" | "input.mouse_click"
            | "input.mouse_scroll" => wants_input,
            "web.search" | "net.fetch" | "skill.create_draft" => wants_web_research,
            "workspace.read" | "workspace.write" | "fs.move" => wants_files,
            "mcp.call" => wants_mcp,
            "skill.read_reference" | "recipe.run" => true,
            _ => false,
        })
        .collect()
}

/// Return the strictly scoped tool catalog for a specialized Sub-Agent role.
pub fn select_tools_for_role(
    role: super::state::SubAgentRole,
    task: &str,
    policy: &[(ToolId, ToolApprovalMode)],
    has_skill_references: bool,
    has_skill_recipes: bool,
    has_selected_skills: bool,
) -> Vec<ToolDefinition> {
    use super::state::SubAgentRole;

    if role == SubAgentRole::General {
        return select_tools_for_task(
            task,
            policy,
            has_skill_references,
            has_skill_recipes,
            has_selected_skills,
        );
    }

    let all = catalog_tool_definitions_for_policy(policy, has_skill_references, has_skill_recipes);
    all.into_iter()
        .filter(|def| {
            let name = def.function.name.as_str();
            if matches!(name, "task.complete" | "task.ask_user" | "skill.read_reference") {
                return true;
            }
            match role {
                SubAgentRole::Workspace => matches!(
                    name,
                    "workspace.read" | "workspace.write" | "fs.move" | "shell.run" | "recipe.run"
                ),
                SubAgentRole::Research => matches!(
                    name,
                    "web.search" | "net.fetch" | "skill.create_draft"
                ),
                SubAgentRole::Desktop => matches!(
                    name,
                    "app.launch"
                        | "app.attach"
                        | "browser.navigate"
                        | "ui.snapshot"
                        | "ui.click"
                        | "ui.type"
                        | "ui.key"
                        | "ui.scroll"
                        | "ui.select"
                        | "ui.focus"
                        | "ui.screenshot"
                        | "input.type_human"
                        | "input.key"
                        | "input.mouse_move"
                        | "input.mouse_click"
                        | "input.mouse_scroll"
                        | "recipe.run"
                ),
                SubAgentRole::Mcp => name == "mcp.call",
                SubAgentRole::General => true,
            }
        })
        .collect()
}

pub fn catalog_tool_definitions_for_policy(
    policy: &[(ToolId, ToolApprovalMode)],
    has_skill_references: bool,
    has_skill_recipes: bool,
) -> Vec<ToolDefinition> {
    let is_enabled = |id: ToolId| -> bool {
        policy
            .iter()
            .find(|(t, _)| *t == id)
            .map(|(_, m)| *m != ToolApprovalMode::Disabled)
            .unwrap_or_else(|| id.default_mode() != ToolApprovalMode::Disabled)
    };

    let mut defs = Vec::new();
    if is_enabled(ToolId::AppLaunch) {
        defs.push(ToolDefinition::function(
            "app.launch",
            "Launch firefox or libreoffice-writer.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "app.attach",
            "Attach to running firefox or libreoffice-writer.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] }
                }
            }),
        ));
    }
    if is_enabled(ToolId::UiObserve) {
        defs.push(ToolDefinition::function(
            "ui.snapshot",
            "Inspect active window accessibility tree with element refs.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] }
                }
            }),
        ));
    }
    if is_enabled(ToolId::UiActivate) {
        defs.push(ToolDefinition::function(
            "ui.click",
            "Click element_ref from latest ui.snapshot.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string" }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "ui.focus",
            "Focus element_ref from latest ui.snapshot.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string" }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "ui.select",
            "Select option inside element_ref.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref", "option"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string" },
                    "option": { "type": "string" }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "ui.scroll",
            "Scroll active window (up/down/left/right, 1..10).",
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
        ));
    }
    if is_enabled(ToolId::UiTypeText) {
        defs.push(ToolDefinition::function(
            "ui.type",
            "Type text into editable element_ref.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "element_ref", "text"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "element_ref": { "type": "string" },
                    "text": { "type": "string" }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "ui.key",
            "Send allow-listed key chord (e.g. Return, Ctrl+s).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application", "key"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] },
                    "key": { "type": "string" }
                }
            }),
        ));
    }
    if is_enabled(ToolId::UiScreenshot) {
        defs.push(ToolDefinition::function(
            "ui.screenshot",
            "Capture local screenshot of active target window.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["application"],
                "properties": {
                    "application": { "type": "string", "enum": ["firefox", "libreoffice-writer"] }
                }
            }),
        ));
    }
    if is_enabled(ToolId::BrowserNavigate) {
        defs.push(ToolDefinition::function(
            "browser.navigate",
            "Open an HTTP(S) URL in Firefox.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": { "url": { "type": "string" } }
            }),
        ));
    }
    if is_enabled(ToolId::WorkspaceRead) {
        defs.push(ToolDefinition::function(
            "workspace.read",
            "Read a relative UTF-8 workspace file.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": { "path": { "type": "string" } }
            }),
        ));
    }
    if is_enabled(ToolId::WorkspaceWrite) {
        defs.push(ToolDefinition::function(
            "workspace.write",
            "Create a new UTF-8 file in workspace root.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "content"],
                "properties": { "path": { "type": "string" }, "content": { "type": "string" } }
            }),
        ));
    }
    if is_enabled(ToolId::FsMove) {
        defs.push(ToolDefinition::function(
            "fs.move",
            "Move a workspace file (no overwrite).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["source", "destination"],
                "properties": {
                    "source": { "type": "string" },
                    "destination": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }
            }),
        ));
    }
    if is_enabled(ToolId::ShellRun) {
        defs.push(ToolDefinition::function(
            "shell.run",
            "Run an OS shell command (always requires fresh user approval).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "working_dir": { "type": "string" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 60 }
                }
            }),
        ));
    }
    if is_enabled(ToolId::WebSearch) {
        defs.push(ToolDefinition::function(
            "web.search",
            "Search the public web for instructions or documentation.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 8 }
                }
            }),
        ));
    }
    if is_enabled(ToolId::NetFetch) {
        defs.push(ToolDefinition::function(
            "net.fetch",
            "Read-only HTTPS GET fetch returning clean readable text.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": { "url": { "type": "string" } }
            }),
        ));
    }
    if is_enabled(ToolId::SystemInput) {
        defs.push(ToolDefinition::function(
            "input.type_human",
            "Type text via the system keyboard with human-like cadence.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "wpm": { "type": "integer", "minimum": 30, "maximum": 140 }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "input.key",
            "Press a system key or shortcut chord (e.g. Return, Tab, Ctrl+c, Alt+Tab).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["key"],
                "properties": { "key": { "type": "string" } }
            }),
        ));
        defs.push(ToolDefinition::function(
            "input.mouse_move",
            "Move the mouse pointer smoothly along a human-like path to (x, y).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["x", "y"],
                "properties": {
                    "x": { "type": "integer", "minimum": 0, "maximum": 16384 },
                    "y": { "type": "integer", "minimum": 0, "maximum": 16384 },
                    "duration_ms": { "type": "integer", "minimum": 80, "maximum": 1500 }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "input.mouse_click",
            "Click the mouse (optionally moving smoothly to x, y first).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double_click": { "type": "boolean" },
                    "x": { "type": "integer", "minimum": 0, "maximum": 16384 },
                    "y": { "type": "integer", "minimum": 0, "maximum": 16384 }
                }
            }),
        ));
        defs.push(ToolDefinition::function(
            "input.mouse_scroll",
            "Scroll the mouse wheel smoothly.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["direction", "amount"],
                "properties": {
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "amount": { "type": "integer", "minimum": 1, "maximum": 10 }
                }
            }),
        ));
    }
    defs.push(ToolDefinition::function(
        "skill.create_draft",
        "Draft a reusable v2 SKILL.md package after researching a missing skill.",
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "description", "when_to_use", "procedure"],
            "properties": {
                "name": { "type": "string" },
                "description": { "type": "string" },
                "capabilities": { "type": "array", "items": { "type": "string" } },
                "when_to_use": { "type": "string" },
                "procedure": { "type": "array", "items": { "type": "string" } },
                "tips_and_pitfalls": { "type": "array", "items": { "type": "string" } },
                "success_criteria": { "type": "array", "items": { "type": "string" } },
                "source_urls": { "type": "array", "items": { "type": "string" } }
            }
        }),
    ));
    if is_enabled(ToolId::McpCall) {
        defs.push(ToolDefinition::function(
            "mcp.call",
            "Call a tool on a registered MCP server.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["server", "tool"],
                "properties": {
                    "server": { "type": "string" },
                    "tool": { "type": "string" },
                    "args": { "type": "object" }
                }
            }),
        ));
    }
    if has_skill_references {
        defs.push(ToolDefinition::function(
            "skill.read_reference",
            "Read a reference file from a selected skill.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["skill", "reference"],
                "properties": { "skill": { "type": "string" }, "reference": { "type": "string" } }
            }),
        ));
    }
    if has_skill_recipes {
        defs.push(ToolDefinition::function(
            "recipe.run",
            "Run a JSON recipe from a selected skill.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["skill", "recipe"],
                "properties": {
                    "skill": { "type": "string" },
                    "recipe": { "type": "string" },
                    "url": { "type": "string" }
                }
            }),
        ));
    }
    defs.push(ToolDefinition::function(
        "task.ask_user",
        "Ask the user when uncertain or UI diverges.",
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["question", "reason"],
            "properties": { "question": { "type": "string" }, "reason": { "type": "string" } }
        }),
    ));
    defs.push(ToolDefinition::function(
        "task.complete",
        "Signal task completion with a concise summary.",
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["summary"],
            "properties": { "summary": { "type": "string" } }
        }),
    ));
    defs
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
            let command = match (args.command, args.program) {
                (Some(cmd), _) => cmd,
                (None, Some(prog)) => {
                    if args.args.is_empty() {
                        prog
                    } else {
                        format!("{prog} {}", args.args.join(" "))
                    }
                }
                (None, None) => bail!("shell.run requires 'command'"),
            };
            validate_os_command(&command, args.working_dir.as_deref())?;
            Ok(ValidatedToolCall::ShellRun {
                command,
                working_dir: args.working_dir,
                timeout_secs: args.timeout_secs.clamp(1, 60),
            })
        }
        "web.search" => {
            let args: WebSearchArgs = parse_args(name, &raw.function.arguments)?;
            let q = args.query.trim();
            if q.is_empty() || q.len() > 256 {
                bail!("web.search query must be between 1 and 256 bytes");
            }
            Ok(ValidatedToolCall::WebSearch {
                query: q.to_owned(),
                max_results: args.max_results.clamp(1, 8),
            })
        }
        "net.fetch" => {
            let args: NetFetchArgs = parse_args(name, &raw.function.arguments)?;
            let parsed = validate_fetch_url(&args.url)?;
            Ok(ValidatedToolCall::NetFetch {
                url: parsed.to_string(),
            })
        }
        "input.type_human" => {
            let args: InputTypeHumanArgs = parse_args(name, &raw.function.arguments)?;
            if args.text.is_empty()
                || args.text.len() > MAX_HUMAN_TYPE_BYTES
                || args.text.contains('\0')
            {
                bail!("input.type_human text must be 1 to {MAX_HUMAN_TYPE_BYTES} bytes with no NUL characters");
            }
            Ok(ValidatedToolCall::InputTypeHuman {
                text: args.text,
                wpm: args.wpm.clamp(30, 140),
            })
        }
        "input.key" => {
            let args: InputKeyArgs = parse_args(name, &raw.function.arguments)?;
            validate_system_key(&args.key)?;
            Ok(ValidatedToolCall::InputKey { key: args.key })
        }
        "input.mouse_move" => {
            let args: InputMouseMoveArgs = parse_args(name, &raw.function.arguments)?;
            validate_screen_coords(args.x, args.y)?;
            Ok(ValidatedToolCall::InputMouseMove {
                x: args.x,
                y: args.y,
                duration_ms: args.duration_ms.clamp(80, 1500),
            })
        }
        "input.mouse_click" => {
            let args: InputMouseClickArgs = parse_args(name, &raw.function.arguments)?;
            let button = MouseButton::parse(&args.button)?;
            if let (Some(x), Some(y)) = (args.x, args.y) {
                validate_screen_coords(x, y)?;
            } else if args.x.is_some() || args.y.is_some() {
                bail!("input.mouse_click requires both x and y when specifying coordinates");
            }
            Ok(ValidatedToolCall::InputMouseClick {
                button,
                double_click: args.double_click,
                x: args.x,
                y: args.y,
            })
        }
        "input.mouse_scroll" => {
            let args: InputMouseScrollArgs = parse_args(name, &raw.function.arguments)?;
            if !(1..=10).contains(&args.amount) {
                bail!("input.mouse_scroll amount must be between 1 and 10");
            }
            Ok(ValidatedToolCall::InputMouseScroll {
                direction: args.direction,
                amount: args.amount,
            })
        }
        "skill.create_draft" => {
            let args: SkillCreateDraftArgs = parse_args(name, &raw.function.arguments)?;
            if args.name.trim().is_empty() || args.name.len() > 64 {
                bail!("skill.create_draft name must be 1 to 64 bytes");
            }
            if args.description.trim().is_empty() || args.description.len() > 512 {
                bail!("skill.create_draft description must be 1 to 512 bytes");
            }
            if args.when_to_use.trim().is_empty() || args.when_to_use.len() > 1024 {
                bail!("skill.create_draft when_to_use must be 1 to 1024 bytes");
            }
            Ok(ValidatedToolCall::SkillCreateDraft {
                name: args.name,
                description: args.description,
                capabilities: args.capabilities,
                when_to_use: args.when_to_use,
                procedure: args.procedure,
                tips_and_pitfalls: args.tips_and_pitfalls,
                success_criteria: args.success_criteria,
                source_urls: args.source_urls,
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
