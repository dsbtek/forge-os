use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::json;
use tracing::{error, info, info_span, warn, Instrument};

use crate::{
    model::{
        protocol::{AgentChatMessage, GatewayResponseMeta, RawToolCall, ToolDefinition},
        provider::{EgressClass, ModelProvider},
    },
    observability::format_error_chain,
    trace::{ExecutionTrace, LifecycleStage, StageStatus},
};

use super::{
    audit::AuditEntry,
    loop_engine::UserClarifier,
    queue::{wait_for_subtask_results, SubTaskResult, TaskEnvelope, TaskQueue},
    state::{
        AgentReport, LoopBudget, SubAgentRole, SubTaskLiveStatus, SubTaskReport, SubTaskStatus,
        TaskState,
    },
    verifier::VerificationCheckEvidence,
    worker::{spawn_worker_pool, SubAgentRuntimeFactory},
};

const MAX_SUPERVISOR_TURNS: usize = 6;
const MAX_SUBTASKS_PER_DELEGATION: usize = 6;
const MAX_TOTAL_SUBTASKS_PER_TASK: usize = 12;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegatePayload {
    subtasks: Vec<DelegateSubTaskSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateSubTaskSpec {
    id: String,
    role: String,
    instruction: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskUserPayload {
    question: String,
    #[serde(default = "default_ask_reason")]
    reason: String,
}

fn default_ask_reason() -> String {
    "clarification_needed".to_owned()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RespondPayload {
    summary: String,
    #[serde(default = "default_respond_status")]
    status: String,
}

fn default_respond_status() -> String {
    "completed".to_owned()
}

pub fn supervisor_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition::function(
            "orchestrator.delegate",
            "Delegate one or more bounded subtasks to specialized sub-agents via the message queue. Independent subtasks execute in parallel; use `depends_on` for sequential ordering.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["subtasks"],
                "properties": {
                    "subtasks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_SUBTASKS_PER_DELEGATION,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "role", "instruction"],
                            "properties": {
                                "id": { "type": "string", "minLength": 1, "maxLength": 48 },
                                "role": { "type": "string", "enum": ["workspace", "research", "desktop", "mcp", "general"] },
                                "instruction": { "type": "string", "minLength": 1, "maxLength": 2048 },
                                "depends_on": {
                                    "type": "array",
                                    "items": { "type": "string" }
                                },
                                "max_steps": { "type": "integer", "minimum": 1, "maximum": 12 }
                            }
                        }
                    }
                }
            }),
        ),
        ToolDefinition::function(
            "orchestrator.ask_user",
            "Ask the user a clarifying question when the request is ambiguous or requires user input before delegating.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["question"],
                "properties": {
                    "question": { "type": "string", "minLength": 1, "maxLength": 512 },
                    "reason": { "type": "string", "maxLength": 256 }
                }
            }),
        ),
        ToolDefinition::function(
            "orchestrator.respond",
            "Return the final synthesized response to the user after all required subtasks have finished (or directly for pure conversational questions).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["summary"],
                "properties": {
                    "summary": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "status": { "type": "string", "enum": ["completed", "partial", "failed"] }
                }
            }),
        ),
    ]
}

fn build_supervisor_system_prompt() -> String {
    "You are the ForgeOS Supervisor Agent.\n\
    Your job is to interact with the user, decide whether a request requires action, decompose actionable work into concrete subtasks, delegate them to specialized sub-agents via `orchestrator.delegate`, review their results, and synthesize a clear final response via `orchestrator.respond`.\n\n\
    Available sub-agent roles:\n\
    - `workspace`: reading/writing/moving workspace files and running safe OS/git/build shell commands.\n\
    - `research`: web search (`web.search`), fetching URLs (`net.fetch`), and drafting reusable skills.\n\
    - `desktop`: launching/controlling desktop apps (Firefox, LibreOffice Writer), accessibility UI actions, and input.\n\
    - `mcp`: calling registered external MCP server tools.\n\
    - `general`: multi-domain fallback when a subtask spans multiple categories.\n\n\
    Rules:\n\
    1. You do NOT have direct OS, shell, file, or desktop tools. Always delegate execution work using `orchestrator.delegate`.\n\
    2. For pure conversational questions or greetings that require no tools, reply directly with `orchestrator.respond`.\n\
    3. Break independent work into separate subtasks without `depends_on` so sub-agents run in parallel; use `depends_on` only when one subtask needs another's result.\n\
    4. After receiving `SUBTASK_RESULTS`, synthesize a concise, accurate, natural spoken-friendly final answer via `orchestrator.respond`, or delegate a recovery subtask if a subtask failed.\n\
    5. Never claim an action succeeded if the sub-agent reported `failed` or `partial`.\n\
    6. Keep `orchestrator.respond` summaries crisp and clear (avoid raw markdown tables or verbose boilerplate) because your response may be read aloud to the user via voice."
        .to_owned()
}

/// Run a user task through the Supervisor -> Message Queue -> Sub-Agent Worker Pool orchestrator.
#[allow(clippy::too_many_arguments)]
pub async fn run_supervised_task(
    task_id: String,
    task: &str,
    supervisor_provider: &dyn ModelProvider,
    queue: Arc<dyn TaskQueue>,
    worker_factory: Arc<dyn SubAgentRuntimeFactory>,
    clarifier: &mut dyn UserClarifier,
    budget: LoopBudget,
    max_concurrency: usize,
    cancelled: Arc<AtomicBool>,
    mut on_progress: Box<dyn FnMut(Vec<SubTaskLiveStatus>) + Send>,
) -> Result<AgentReport> {
    let span = info_span!(
        "supervisor.task",
        task_id = %task_id,
        provider_id = supervisor_provider.provider_id(),
        max_concurrency,
    );
    async move {
        let started = Instant::now();
        let mut trace = ExecutionTrace::new();
        let mut state_history = vec![TaskState::Planning];
        let mut all_subtask_reports: Vec<SubTaskReport> = Vec::new();
        let mut all_audit_entries: Vec<AuditEntry> = Vec::new();
        let mut all_evidence: Vec<VerificationCheckEvidence> = Vec::new();
        let mut all_skills: Vec<String> = Vec::new();
        let mut total_tokens: u64 = 0;
        let mut total_steps: usize = 0;
        let mut total_delegated: usize = 0;
        let mut existing_ids: HashSet<String> = HashSet::new();
        let mut last_gateway_meta: Option<GatewayResponseMeta> = None;

        trace.record(
            LifecycleStage::Accept,
            StageStatus::Ok,
            format!(
                "Supervisor accepted task {task_id} (provider: {}, concurrency: {max_concurrency})",
                supervisor_provider.provider_id()
            ),
        );

        let worker_done = Arc::new(AtomicBool::new(false));
        let worker_handle = spawn_worker_pool(
            Arc::clone(&queue),
            worker_factory,
            max_concurrency,
            Arc::clone(&cancelled),
            Arc::clone(&worker_done),
        );

        let tools = supervisor_tool_definitions();
        let mut messages = vec![
            AgentChatMessage::system(build_supervisor_system_prompt()),
            AgentChatMessage::user(task),
        ];

        let mut final_outcome: Option<(TaskState, String, Option<String>, Option<String>)> = None;

        for turn_idx in 1..=MAX_SUPERVISOR_TURNS {
            if cancelled.load(Ordering::Relaxed) {
                queue.cancel_parent(&task_id);
                final_outcome = Some((
                    TaskState::Cancelled,
                    "Task was cancelled by the user.".to_owned(),
                    Some("cancelled".to_owned()),
                    None,
                ));
                break;
            }
            if started.elapsed() >= budget.max_wall_clock {
                queue.cancel_parent(&task_id);
                final_outcome = Some((
                    TaskState::Partial,
                    "Supervisor stopped because the wall-clock budget was reached.".to_owned(),
                    Some("max_wall_clock_exceeded".to_owned()),
                    None,
                ));
                break;
            }
            if total_tokens >= budget.max_total_tokens {
                queue.cancel_parent(&task_id);
                final_outcome = Some((
                    TaskState::Partial,
                    "Supervisor stopped because the token budget was reached.".to_owned(),
                    Some("max_tokens_exceeded".to_owned()),
                    None,
                ));
                break;
            }

            let turn_span = info_span!("supervisor.turn", turn = turn_idx);
            let turn_res = supervisor_provider
                .chat_with_tools(&messages, &tools, &[EgressClass::TaskText])
                .instrument(turn_span)
                .await;

            let turn = match turn_res {
                Ok(t) => t,
                Err(err) => {
                    error!(
                        turn = turn_idx,
                        error = %err,
                        error_chain = %format_error_chain(&err),
                        "Supervisor model provider failed"
                    );
                    trace.record(
                        LifecycleStage::Plan,
                        StageStatus::Failed,
                        format!("Supervisor model error: {err}"),
                    );
                    final_outcome = Some((
                        TaskState::Failed,
                        "Supervisor model provider failed during orchestration.".to_owned(),
                        Some(err.to_string()),
                        None,
                    ));
                    break;
                }
            };

            if let Some(usage) = turn.usage {
                total_tokens = total_tokens.saturating_add(usage.total_tokens as u64);
            }
            if turn.meta != GatewayResponseMeta::default() {
                last_gateway_meta = Some(turn.meta.clone());
            }

            // Plain text response with no tool call -> treat as final answer.
            if turn.tool_calls.is_empty() {
                let reply = turn
                    .content
                    .unwrap_or_else(|| "Supervisor completed without further actions.".to_owned());
                let derived = derive_final_state("completed", &all_subtask_reports);
                final_outcome = Some((derived, reply, None, None));
                break;
            }

            let raw_call: RawToolCall = turn.tool_calls[0].clone();
            messages.push(AgentChatMessage::assistant(
                turn.content,
                vec![raw_call.clone()],
            ));

            match raw_call.function.name.as_str() {
                "orchestrator.respond" => {
                    match serde_json::from_str::<RespondPayload>(&raw_call.function.arguments) {
                        Ok(resp) => {
                            let state = derive_final_state(&resp.status, &all_subtask_reports);
                            let reason = if state == TaskState::Verified {
                                None
                            } else {
                                Some(resp.status)
                            };
                            final_outcome = Some((state, resp.summary, reason, None));
                            break;
                        }
                        Err(err) => {
                            warn!(error = %err, "Invalid orchestrator.respond arguments");
                            messages.push(AgentChatMessage::tool_result(
                                &raw_call.id,
                                format!("VALIDATION_ERROR: invalid orchestrator.respond payload: {err}"),
                            ));
                        }
                    }
                }
                "orchestrator.ask_user" => {
                    match serde_json::from_str::<AskUserPayload>(&raw_call.function.arguments) {
                        Ok(ask) => {
                            state_history.push(TaskState::AwaitingApproval);
                            match clarifier.ask(&ask.question, &ask.reason)? {
                                Some(answer) => {
                                    messages.push(AgentChatMessage::tool_result(
                                        &raw_call.id,
                                        format!("USER_RESPONSE: {answer}"),
                                    ));
                                }
                                None => {
                                    final_outcome = Some((
                                        TaskState::Partial,
                                        "Paused to ask the user before delegating.".to_owned(),
                                        Some("awaiting_user_clarification".to_owned()),
                                        Some(ask.question),
                                    ));
                                    break;
                                }
                            }
                        }
                        Err(err) => {
                            warn!(error = %err, "Invalid orchestrator.ask_user arguments");
                            messages.push(AgentChatMessage::tool_result(
                                &raw_call.id,
                                format!("VALIDATION_ERROR: invalid orchestrator.ask_user payload: {err}"),
                            ));
                        }
                    }
                }
                "orchestrator.delegate" => {
                    let parsed = match serde_json::from_str::<DelegatePayload>(
                        &raw_call.function.arguments,
                    ) {
                        Ok(p) => p,
                        Err(err) => {
                            warn!(error = %err, "Invalid orchestrator.delegate arguments");
                            messages.push(AgentChatMessage::tool_result(
                                &raw_call.id,
                                format!("VALIDATION_ERROR: invalid orchestrator.delegate payload: {err}"),
                            ));
                            continue;
                        }
                    };

                    let remaining_slots = MAX_TOTAL_SUBTASKS_PER_TASK.saturating_sub(total_delegated);
                    let remaining_secs = budget
                        .max_wall_clock
                        .saturating_sub(started.elapsed())
                        .as_secs()
                        .max(10);
                    let remaining_tokens = budget
                        .max_total_tokens
                        .saturating_sub(total_tokens)
                        .max(1024);

                    let envelopes = match validate_and_build_envelopes(
                        &task_id,
                        &parsed.subtasks,
                        &existing_ids,
                        remaining_slots,
                        budget.max_steps,
                        remaining_secs,
                        remaining_tokens,
                    ) {
                        Ok(envs) => envs,
                        Err(err) => {
                            warn!(error = %err, "Rejected invalid delegation batch");
                            messages.push(AgentChatMessage::tool_result(
                                &raw_call.id,
                                format!("VALIDATION_ERROR: {err}"),
                            ));
                            continue;
                        }
                    };

                    state_history.push(TaskState::Executing);
                    let mut batch_ids = Vec::with_capacity(envelopes.len());
                    for env in envelopes {
                        existing_ids.insert(env.subtask_id.clone());
                        batch_ids.push(env.subtask_id.clone());
                        total_delegated += 1;
                        trace.record(
                            LifecycleStage::Execute,
                            StageStatus::Ok,
                            format!(
                                "Delegated subtask '{}' (role: {}, deps: {:?})",
                                env.subtask_id,
                                env.role.as_str(),
                                env.depends_on
                            ),
                        );
                        queue.enqueue(env)?;
                    }

                    info!(
                        batch_size = batch_ids.len(),
                        "Supervisor waiting for sub-agent results from message queue"
                    );
                    let results = wait_for_subtask_results(
                        queue.as_ref(),
                        &task_id,
                        &batch_ids,
                        &cancelled,
                        on_progress.as_mut(),
                    )
                    .await;

                    let formatted = aggregate_and_format_results(
                        results,
                        &mut all_subtask_reports,
                        &mut all_audit_entries,
                        &mut all_evidence,
                        &mut all_skills,
                        &mut total_tokens,
                        &mut total_steps,
                        &mut trace,
                    );
                    state_history.push(TaskState::Verifying);
                    messages.push(AgentChatMessage::tool_result(&raw_call.id, formatted));
                }
                other => {
                    warn!(tool = other, "Supervisor attempted unknown tool");
                    messages.push(AgentChatMessage::tool_result(
                        &raw_call.id,
                        format!(
                            "VALIDATION_ERROR: unknown supervisor tool '{other}'. Use orchestrator.delegate, orchestrator.ask_user, or orchestrator.respond."
                        ),
                    ));
                }
            }
        }

        worker_done.store(true, Ordering::Relaxed);
        queue.work_notify().notify_waiters();
        let _ = worker_handle.await;

        let (final_state, summary, reason, pending_question) = final_outcome.unwrap_or_else(|| {
            let state = if all_subtask_reports.is_empty() {
                TaskState::Partial
            } else {
                derive_final_state("partial", &all_subtask_reports)
            };
            (
                state,
                "Supervisor reached maximum orchestration turns before finalizing.".to_owned(),
                Some("max_supervisor_turns_exceeded".to_owned()),
                None,
            )
        });

        state_history.push(final_state);
        trace.record(
            LifecycleStage::Report,
            match final_state {
                TaskState::Verified | TaskState::Partial => StageStatus::Ok,
                TaskState::Cancelled => StageStatus::Denied,
                _ => StageStatus::Failed,
            },
            format!(
                "Supervisor finished: {} ({} subtask(s))",
                final_state.as_str(),
                all_subtask_reports.len()
            ),
        );

        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(
            final_state = ?final_state,
            subtasks = all_subtask_reports.len(),
            steps_executed = total_steps,
            tokens_used = total_tokens,
            elapsed_ms,
            "Supervisor orchestration finished"
        );

        Ok(AgentReport {
            task_id,
            provider_id: format!("supervisor:{}", supervisor_provider.provider_id()),
            final_state,
            state_history,
            summary,
            reason,
            pending_question,
            steps_executed: total_steps,
            replan_count: 0,
            compactions_triggered: 0,
            tokens_used: total_tokens,
            elapsed_ms,
            last_gateway_meta,
            selected_skills: all_skills,
            verification_evidence: all_evidence,
            subtasks: all_subtask_reports,
            trace,
            audit_entries: all_audit_entries,
        })
    }
    .instrument(span)
    .await
}

fn derive_final_state(requested_status: &str, subtasks: &[SubTaskReport]) -> TaskState {
    if requested_status.eq_ignore_ascii_case("failed") {
        return TaskState::Failed;
    }
    if requested_status.eq_ignore_ascii_case("partial") {
        return TaskState::Partial;
    }
    if subtasks.is_empty() {
        return TaskState::Verified;
    }
    let any_failed = subtasks
        .iter()
        .any(|s| matches!(s.status, SubTaskStatus::Failed | SubTaskStatus::Cancelled));
    let any_partial = subtasks
        .iter()
        .any(|s| s.status == SubTaskStatus::Partial);
    let any_verified = subtasks
        .iter()
        .any(|s| s.status == SubTaskStatus::Verified);

    if any_failed && !any_verified {
        TaskState::Failed
    } else if any_failed || any_partial {
        TaskState::Partial
    } else {
        TaskState::Verified
    }
}

#[allow(clippy::too_many_arguments)]
fn aggregate_and_format_results(
    results: Vec<SubTaskResult>,
    all_subtask_reports: &mut Vec<SubTaskReport>,
    all_audit_entries: &mut Vec<AuditEntry>,
    all_evidence: &mut Vec<VerificationCheckEvidence>,
    all_skills: &mut Vec<String>,
    total_tokens: &mut u64,
    total_steps: &mut usize,
    trace: &mut ExecutionTrace,
) -> String {
    let mut lines = vec!["SUBTASK_RESULTS:".to_owned()];
    for res in results {
        let status = SubTaskStatus::from_task_state(res.report.final_state);
        *total_tokens = total_tokens.saturating_add(res.report.tokens_used);
        *total_steps = total_steps.saturating_add(res.report.steps_executed);
        all_audit_entries.extend(res.report.audit_entries);
        all_evidence.extend(res.report.verification_evidence);
        for sk in &res.report.selected_skills {
            if !all_skills.contains(sk) {
                all_skills.push(sk.clone());
            }
        }
        trace.record(
            LifecycleStage::Verify,
            match status {
                SubTaskStatus::Verified => StageStatus::Ok,
                SubTaskStatus::Partial => StageStatus::Skipped,
                SubTaskStatus::Cancelled => StageStatus::Denied,
                _ => StageStatus::Failed,
            },
            format!(
                "Subtask '{}' ({}) ended {:?} in {}ms",
                res.subtask_id,
                res.role.as_str(),
                status,
                res.report.elapsed_ms
            ),
        );
        lines.push(format!(
            "- [{}] role={} status={:?} steps={} summary={}{}",
            res.subtask_id,
            res.role.as_str(),
            status,
            res.report.steps_executed,
            res.report.summary,
            res.report
                .reason
                .as_deref()
                .map(|r| format!(" (reason: {r})"))
                .unwrap_or_default()
        ));
        all_subtask_reports.push(SubTaskReport {
            subtask_id: res.subtask_id,
            role: res.role,
            status,
            summary: res.report.summary,
            steps_executed: res.report.steps_executed,
            tokens_used: res.report.tokens_used,
            elapsed_ms: res.report.elapsed_ms,
            selected_skills: res.report.selected_skills,
        });
    }
    lines.join("\n")
}

fn validate_and_build_envelopes(
    parent_task_id: &str,
    specs: &[DelegateSubTaskSpec],
    existing_ids: &HashSet<String>,
    remaining_slots: usize,
    default_max_steps: usize,
    remaining_secs: u64,
    remaining_tokens: u64,
) -> Result<Vec<TaskEnvelope>> {
    if specs.is_empty() || specs.len() > MAX_SUBTASKS_PER_DELEGATION {
        bail!("subtasks must contain between 1 and {MAX_SUBTASKS_PER_DELEGATION} items");
    }
    if specs.len() > remaining_slots {
        bail!("Delegation exceeds maximum of {MAX_TOTAL_SUBTASKS_PER_TASK} subtasks per task");
    }

    let mut batch_ids: HashSet<String> = HashSet::new();
    let mut deps_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut envelopes = Vec::with_capacity(specs.len());

    let per_subtask_tokens = (remaining_tokens / specs.len() as u64).max(1024);

    for spec in specs {
        let id = spec.id.trim().to_owned();
        if id.is_empty() || id.len() > 48 {
            bail!("Subtask id must be 1..=48 characters");
        }
        if existing_ids.contains(&id) || !batch_ids.insert(id.clone()) {
            bail!("Duplicate subtask id '{id}'");
        }
        let role = SubAgentRole::parse(&spec.role).with_context(|| {
            format!(
                "Unknown sub-agent role '{}' (expected workspace, research, desktop, mcp, or general)",
                spec.role
            )
        })?;
        let instruction = spec.instruction.trim().to_owned();
        if instruction.is_empty() {
            bail!("Subtask '{id}' instruction must not be empty");
        }
        deps_map.insert(id.clone(), spec.depends_on.clone());
        envelopes.push(TaskEnvelope {
            subtask_id: id,
            parent_task_id: parent_task_id.to_owned(),
            role,
            instruction,
            depends_on: spec.depends_on.clone(),
            max_steps: spec
                .max_steps
                .unwrap_or(default_max_steps.min(8))
                .clamp(1, 12),
            max_seconds: remaining_secs,
            max_tokens: per_subtask_tokens,
        });
    }

    // Validate all dependencies exist (either in prior batches or current batch) and have no cycles.
    for (id, deps) in &deps_map {
        for dep in deps {
            if dep == id {
                bail!("Subtask '{id}' cannot depend on itself");
            }
            if !existing_ids.contains(dep) && !batch_ids.contains(dep) {
                bail!("Subtask '{id}' depends on unknown subtask '{dep}'");
            }
        }
    }
    ensure_acyclic(&deps_map)?;

    Ok(envelopes)
}

fn ensure_acyclic(deps_map: &HashMap<String, Vec<String>>) -> Result<()> {
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: HashMap<&str, u8> = HashMap::new();
    fn dfs<'a>(
        node: &'a str,
        deps_map: &'a HashMap<String, Vec<String>>,
        state: &mut HashMap<&'a str, u8>,
    ) -> Result<()> {
        match state.get(node).copied().unwrap_or(0) {
            1 => bail!("Cyclic dependency detected involving subtask '{node}'"),
            2 => return Ok(()),
            _ => {}
        }
        state.insert(node, 1);
        if let Some(deps) = deps_map.get(node) {
            for dep in deps {
                if deps_map.contains_key(dep.as_str()) {
                    dfs(dep.as_str(), deps_map, state)?;
                }
            }
        }
        state.insert(node, 2);
        Ok(())
    }
    for key in deps_map.keys() {
        dfs(key.as_str(), deps_map, &mut state)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    };

    use anyhow::Result;
    use serde_json::json;

    use crate::{
        agent::{
            audit::AuditDecision,
            loop_engine::{ToolExecutionOutput, ToolExecutor, ToolPolicyGate, UserClarifier},
            queue::{LocalDurableQueue, TaskEnvelope},
            state::{LoopBudget, SubAgentRole, SubTaskStatus, TaskState},
            validator::{RiskLevel, ValidatedToolCall},
            verifier::{TaskVerifier, VerificationContext, VerificationOutcome},
            worker::{SubAgentRuntime, SubAgentRuntimeFactory},
        },
        model::{
            protocol::{AgentChatMessage, GatewayResponseMeta, RawFunctionCall, RawToolCall, ToolDefinition},
            provider::{BoxFuture, EgressClass, EgressPolicy, ModelProvider, ProviderKind, ProviderTurn},
        },
    };

    use super::run_supervised_task;

    struct ScriptedProvider {
        id: String,
        turns: Mutex<Vec<ProviderTurn>>,
    }

    impl ScriptedProvider {
        fn new(id: &str, turns: Vec<ProviderTurn>) -> Self {
            Self {
                id: id.to_owned(),
                turns: Mutex::new(turns),
            }
        }
    }

    impl ModelProvider for ScriptedProvider {
        fn provider_id(&self) -> &str {
            &self.id
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::LocalLoopback
        }
        fn egress_policy(&self) -> &EgressPolicy {
            &EgressPolicy::LocalOnly
        }
        fn chat_with_tools<'a>(
            &'a self,
            _messages: &'a [AgentChatMessage],
            _tools: &'a [ToolDefinition],
            _egress_classes: &'a [EgressClass],
        ) -> BoxFuture<'a, Result<ProviderTurn>> {
            let next = self.turns.lock().unwrap().remove(0);
            Box::pin(async move { Ok(next) })
        }
    }

    struct AllowAllGate;
    impl ToolPolicyGate for AllowAllGate {
        fn authorize(&mut self, _call: &ValidatedToolCall, _risk: RiskLevel) -> Result<AuditDecision> {
            Ok(AuditDecision::Allowed)
        }
    }

    struct MockExecutor;
    impl ToolExecutor for MockExecutor {
        fn execute<'a>(&'a mut self, _call: &'a ValidatedToolCall) -> BoxFuture<'a, Result<ToolExecutionOutput>> {
            Box::pin(async {
                Ok(ToolExecutionOutput {
                    summary: "ok".to_owned(),
                    verified: true,
                    egress_class: None,
                })
            })
        }
    }

    struct AlwaysVerify;
    impl TaskVerifier for AlwaysVerify {
        fn verify<'a>(&'a self, _ctx: &'a VerificationContext) -> BoxFuture<'a, Result<VerificationOutcome>> {
            Box::pin(async { Ok(VerificationOutcome::Verified { evidence: vec![] }) })
        }
    }

    struct NoClarifier;
    impl UserClarifier for NoClarifier {
        fn ask(&mut self, _q: &str, _r: &str) -> Result<Option<String>> {
            Ok(None)
        }
    }

    struct MockWorkerFactory {
        invocations: AtomicUsize,
    }

    impl SubAgentRuntimeFactory for MockWorkerFactory {
        fn build_runtime<'a>(
            &'a self,
            envelope: &'a TaskEnvelope,
            _cancelled: Arc<AtomicBool>,
        ) -> BoxFuture<'a, Result<SubAgentRuntime>> {
            let idx = self.invocations.fetch_add(1, Ordering::Relaxed) + 1;
            let summary = format!("Completed {} ({:?}) #{idx}", envelope.subtask_id, envelope.role);
            Box::pin(async move {
                let provider = ScriptedProvider::new(
                    "mock-worker",
                    vec![ProviderTurn {
                        content: None,
                        tool_calls: vec![RawToolCall {
                            id: format!("wc-{idx}"),
                            kind: "function".to_owned(),
                            function: RawFunctionCall {
                                name: "task.complete".to_owned(),
                                arguments: json!({ "summary": summary }).to_string(),
                            },
                        }],
                        usage: None,
                        meta: GatewayResponseMeta::default(),
                    }],
                );
                Ok(SubAgentRuntime {
                    provider: Box::new(provider),
                    policy_gate: Box::new(AllowAllGate),
                    executor: Box::new(MockExecutor),
                    verifier: Box::new(AlwaysVerify),
                    clarifier: Box::new(NoClarifier),
                    selected_skills: vec![],
                    loaded_skill_bodies: vec![],
                })
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supervisor_delegates_dag_subtasks_and_synthesizes_verified_report() {
        let supervisor = ScriptedProvider::new(
            "mock-supervisor",
            vec![
                ProviderTurn {
                    content: None,
                    tool_calls: vec![RawToolCall {
                        id: "sup-1".to_owned(),
                        kind: "function".to_owned(),
                        function: RawFunctionCall {
                            name: "orchestrator.delegate".to_owned(),
                            arguments: json!({
                                "subtasks": [
                                    {
                                        "id": "research-1",
                                        "role": "research",
                                        "instruction": "Look up Rust docs"
                                    },
                                    {
                                        "id": "workspace-2",
                                        "role": "workspace",
                                        "instruction": "Save summary to notes.md",
                                        "depends_on": ["research-1"]
                                    }
                                ]
                            })
                            .to_string(),
                        },
                    }],
                    usage: None,
                    meta: GatewayResponseMeta::default(),
                },
                ProviderTurn {
                    content: None,
                    tool_calls: vec![RawToolCall {
                        id: "sup-2".to_owned(),
                        kind: "function".to_owned(),
                        function: RawFunctionCall {
                            name: "orchestrator.respond".to_owned(),
                            arguments: json!({
                                "summary": "Researched docs and saved notes.md.",
                                "status": "completed"
                            })
                            .to_string(),
                        },
                    }],
                    usage: None,
                    meta: GatewayResponseMeta::default(),
                },
            ],
        );

        let queue = Arc::new(LocalDurableQueue::in_memory());
        let factory = Arc::new(MockWorkerFactory {
            invocations: AtomicUsize::new(0),
        });
        let mut clarifier = NoClarifier;
        let report = run_supervised_task(
            "task-orch-1".to_owned(),
            "Research Rust docs and save summary",
            &supervisor,
            queue,
            factory,
            &mut clarifier,
            LoopBudget::default(),
            2,
            Arc::new(AtomicBool::new(false)),
            Box::new(|_| {}),
        )
        .await
        .unwrap();

        assert_eq!(report.final_state, TaskState::Verified);
        assert_eq!(report.summary, "Researched docs and saved notes.md.");
        assert_eq!(report.subtasks.len(), 2);
        assert_eq!(report.subtasks[0].subtask_id, "research-1");
        assert_eq!(report.subtasks[0].role, SubAgentRole::Research);
        assert_eq!(report.subtasks[0].status, SubTaskStatus::Verified);
        assert_eq!(report.subtasks[1].subtask_id, "workspace-2");
        assert_eq!(report.subtasks[1].role, SubAgentRole::Workspace);
        assert_eq!(report.subtasks[1].status, SubTaskStatus::Verified);
    }

    #[tokio::test]
    async fn supervisor_answers_conversational_query_directly_without_workers() {
        let supervisor = ScriptedProvider::new(
            "mock-supervisor",
            vec![ProviderTurn {
                content: Some("Hello! I am ForgeOS.".to_owned()),
                tool_calls: vec![],
                usage: None,
                meta: GatewayResponseMeta::default(),
            }],
        );
        let queue = Arc::new(LocalDurableQueue::in_memory());
        let factory = Arc::new(MockWorkerFactory {
            invocations: AtomicUsize::new(0),
        });
        let mut clarifier = NoClarifier;
        let report = run_supervised_task(
            "task-chat-1".to_owned(),
            "Hello!",
            &supervisor,
            queue,
            factory.clone(),
            &mut clarifier,
            LoopBudget::default(),
            2,
            Arc::new(AtomicBool::new(false)),
            Box::new(|_| {}),
        )
        .await
        .unwrap();

        assert_eq!(report.final_state, TaskState::Verified);
        assert!(report.subtasks.is_empty());
        assert_eq!(factory.invocations.load(Ordering::Relaxed), 0);
    }
}
