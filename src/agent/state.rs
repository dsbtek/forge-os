use std::time::Duration;

use serde::Serialize;

use crate::{model::protocol::GatewayResponseMeta, trace::ExecutionTrace};

use super::{audit::AuditEntry, verifier::VerificationCheckEvidence};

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
    pub trace: ExecutionTrace,
    pub audit_entries: Vec<AuditEntry>,
}
