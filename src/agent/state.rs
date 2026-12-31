use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{model::protocol::GatewayResponseMeta, trace::ExecutionTrace};

use super::{audit::AuditEntry, verifier::VerificationCheckEvidence};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentRole {
    Workspace,
    Research,
    Desktop,
    Mcp,
    General,
}

impl SubAgentRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Research => "research",
            Self::Desktop => "desktop",
            Self::Mcp => "mcp",
            Self::General => "general",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "workspace" | "files" | "shell" | "coding" => Some(Self::Workspace),
            "research" | "web" | "search" => Some(Self::Research),
            "desktop" | "browser" | "ui" => Some(Self::Desktop),
            "mcp" | "integrations" => Some(Self::Mcp),
            "general" | "default" => Some(Self::General),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubTaskStatus {
    Queued,
    Running,
    AwaitingApproval,
    Verified,
    Partial,
    Failed,
    Cancelled,
}

impl SubTaskStatus {
    pub fn from_task_state(state: TaskState) -> Self {
        match state {
            TaskState::Verified => Self::Verified,
            TaskState::Partial => Self::Partial,
            TaskState::Failed => Self::Failed,
            TaskState::Cancelled => Self::Cancelled,
            TaskState::AwaitingApproval => Self::AwaitingApproval,
            _ => Self::Running,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SubTaskLiveStatus {
    pub subtask_id: String,
    pub role: SubAgentRole,
    pub status: SubTaskStatus,
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub steps_executed: usize,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SubTaskReport {
    pub subtask_id: String,
    pub role: SubAgentRole,
    pub status: SubTaskStatus,
    pub summary: String,
    pub steps_executed: usize,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
    pub selected_skills: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Planning,
    SelectingSkills,
    Executing,
    AwaitingApproval,
    Verifying,
    Verified,
    Partial,
    Failed,
    Cancelled,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::SelectingSkills => "selecting_skills",
            Self::Executing => "executing",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Verifying => "verifying",
            Self::Verified => "verified",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoopBudget {
    pub max_steps: usize,
    pub max_wall_clock: Duration,
    pub max_total_tokens: u64,
    pub max_invalid_tool_calls: usize,
    pub max_replans: usize,
    pub max_consecutive_errors: usize,
}

impl Default for LoopBudget {
    fn default() -> Self {
        Self {
            max_steps: 12,
            max_wall_clock: Duration::from_secs(120),
            max_total_tokens: 32_000,
            max_invalid_tool_calls: 3,
            max_replans: 2,
            max_consecutive_errors: 2,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentReport {
    pub task_id: String,
    pub provider_id: String,
    pub final_state: TaskState,
    pub state_history: Vec<TaskState>,
    pub summary: String,
    pub reason: Option<String>,
    pub pending_question: Option<String>,
    pub steps_executed: usize,
    pub replan_count: usize,
    pub compactions_triggered: usize,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_gateway_meta: Option<GatewayResponseMeta>,
    pub selected_skills: Vec<String>,
    pub verification_evidence: Vec<VerificationCheckEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<SubTaskReport>,
    pub trace: ExecutionTrace,
    pub audit_entries: Vec<AuditEntry>,
}
