use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::{
    agent::{
        audit::{append_audit_entries, AuditDecision},
        loop_engine::{
            run_agent_loop, ToolExecutionOutput, ToolExecutor, ToolPolicyGate, UserClarifier,
        },
        state::{AgentReport, LoopBudget, TaskState},
        surfaces::{fetch_readonly_url, move_workspace_file, run_sandboxed_shell},
        validator::{RiskLevel, ValidatedToolCall},
        verifier::RuntimeTaskVerifier,
    },
    config::Settings,
    desktop::{self, DesktopAdapter, PlatformDesktopAdapter, SnapshotRegistry},
    model::{
        provider::BoxFuture, EgressClass, EgressPolicy, ModelClient, OpenAiCompatibleProvider,
    },
    policy::tool_config::{self, ToolApprovalMode, ToolId},
    skills::v2::{
        check_skill_capabilities, discover_skill_packages, load_skill_body, read_skill_reference,
        retrieve_skills_v2, SkillV2Package,
    },
    storage::ensure_private_directory,
    voice::{
        self,
        pipeline::{
            match_wake_phrase, record_ephemeral_wav, GatewaySttAdapter, GatewayTtsAdapter,
            LocalSystemTts, SpeechToText, TextToSpeech, VoiceSessionMachine, VoiceSessionState,
        },
    },
};

use super::protocol::{
    constant_time_eq, parse_request_line, write_fresh_auth_token, ApprovalAction, IpcRequest,
    IpcRequestKind, IpcResponse, MemorySearchPayload, TaskApprovePayload, TaskCancelPayload,
    TaskStatusPayload, TaskSubmitPayload, VoiceConfigSetPayload, IPC_PROTOCOL_VERSION,
    MAX_IPC_MESSAGE_BYTES,
};

const APPROVAL_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
pub const MAX_CONCURRENT_TASKS: usize = 4;
pub const MAX_RETAINED_TASKS: usize = 100;

fn is_terminal_state(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Verified | TaskState::Partial | TaskState::Failed | TaskState::Cancelled
    )
}

#[derive(Clone, Debug, Serialize)]
pub struct PendingApproval {
    pub primitive: String,
    pub risk_level: RiskLevel,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ServiceTaskRecord {
    pub task_id: String,
    pub state: TaskState,
    pub created_unix_seconds: u64,
    pub pending_approval: Option<PendingApproval>,
    pub report: Option<AgentReport>,
}

struct ManagedTask {
    record: ServiceTaskRecord,
    cancelled: Arc<AtomicBool>,
    approval_response: Arc<Mutex<Option<ApprovalAction>>>,
}

pub struct ServiceConfig {
    pub socket_path: PathBuf,
    pub token_path: PathBuf,
    pub llama_url: String,
    pub model: String,
}

pub struct ServiceState {
    started: Instant,
    auth_token: String,
    llama_url: String,
    model: String,
    next_task_id: AtomicU64,
    tasks: Mutex<BTreeMap<String, ManagedTask>>,
    voice_session: Mutex<VoiceSessionMachine>,
    voice_stop_recording: Arc<AtomicBool>,
    voice_busy: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl ServiceState {
    pub fn new(
        auth_token: String,
        llama_url: String,
        model: String,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        Self {
            started: Instant::now(),
            auth_token,
            llama_url,
            model,
            next_task_id: AtomicU64::new(1),
            tasks: Mutex::new(BTreeMap::new()),
            voice_session: Mutex::new(VoiceSessionMachine::default()),
            voice_stop_recording: Arc::new(AtomicBool::new(false)),
            voice_busy: Arc::new(AtomicBool::new(false)),
            shutdown,
        }
    }

    pub fn submit_task_internal(self: &Arc<Self>, payload: TaskSubmitPayload) -> Result<String> {
        let seq = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let task_id = format!("svc-{now}-{seq}");
        let cancelled = Arc::new(AtomicBool::new(false));
        let approval_response = Arc::new(Mutex::new(None));

        let record = ServiceTaskRecord {
            task_id: task_id.clone(),
            state: TaskState::Planning,
            created_unix_seconds: now,
            pending_approval: None,
            report: None,
        };
        {
            let mut tasks = self.tasks.lock().unwrap();
            let active_count = tasks
                .values()
                .filter(|t| !is_terminal_state(t.record.state))
                .count();
            if active_count >= MAX_CONCURRENT_TASKS {
                bail!(
                    "Service concurrency limit reached ({MAX_CONCURRENT_TASKS} active tasks). Wait for a task to finish or cancel one before submitting another."
                );
            }
            if tasks.len() >= MAX_RETAINED_TASKS {
                let oldest_terminal = tasks
                    .iter()
                    .filter(|(_, t)| is_terminal_state(t.record.state))
                    .min_by_key(|(_, t)| t.record.created_unix_seconds)
                    .map(|(id, _)| id.clone());
                if let Some(evict_id) = oldest_terminal {
                    tasks.remove(&evict_id);
                }
            }
            tasks.insert(
                task_id.clone(),
                ManagedTask {
                    record,
                    cancelled: Arc::clone(&cancelled),
                    approval_response: Arc::clone(&approval_response),
                },
            );
        }

        let state_ref = Arc::clone(self);
        let tid = task_id.clone();
        tokio::spawn(async move {
            run_service_task(state_ref, tid, payload, cancelled, approval_response).await;
        });
        Ok(task_id)
    }

    pub fn handle_request(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        if !constant_time_eq(req.auth_token.as_bytes(), self.auth_token.as_bytes()) {
            return IpcResponse::err(req.request_id, "Unauthorized IPC request");
        }

        match req.kind {
            IpcRequestKind::Health => {
                let tasks = self.tasks.lock().unwrap();
                let active_count = tasks
                    .values()
                    .filter(|t| !is_terminal_state(t.record.state))
                    .count();
                IpcResponse::ok(
                    req.request_id,
                    json!({
                        "status": "ok",
                        "protocol_version": IPC_PROTOCOL_VERSION,
                        "pid": std::process::id(),
                        "uptime_seconds": self.started.elapsed().as_secs(),
                        "active_tasks": active_count,
                        "max_concurrent_tasks": MAX_CONCURRENT_TASKS,
                        "total_tasks": tasks.len(),
                        "desktop_capabilities": desktop::detect_desktop_capabilities(),
                    }),
                )
            }
            IpcRequestKind::TaskSubmit => {
                let payload: TaskSubmitPayload = match serde_json::from_value(req.payload) {
                    Ok(p) => p,
                    Err(err) => {
                        return IpcResponse::err(
                            req.request_id,
                            format!("Invalid task.submit payload: {err}"),
                        );
                    }
                };
                if let Err(err) = payload.validate() {
                    return IpcResponse::err(req.request_id, err.to_string());
                }
                let task_id = match self.submit_task_internal(payload) {
                    Ok(id) => id,
                    Err(err) => return IpcResponse::err(req.request_id, err.to_string()),
                };

                IpcResponse::ok(
                    req.request_id,
                    json!({
                        "task_id": task_id,
                        "state": TaskState::Planning,
                    }),
                )
            }
            IpcRequestKind::TaskStatus => {
                let payload: TaskStatusPayload = match serde_json::from_value(req.payload) {
                    Ok(p) => p,
                    Err(err) => {
                        return IpcResponse::err(
                            req.request_id,
                            format!("Invalid task.status payload: {err}"),
                        );
                    }
                };
                let tasks = self.tasks.lock().unwrap();
                match payload.task_id {
                    Some(tid) => match tasks.get(&tid) {
                        Some(managed) => match serde_json::to_value(&managed.record) {
                            Ok(val) => IpcResponse::ok(req.request_id, val),
                            Err(err) => IpcResponse::err(req.request_id, err.to_string()),
                        },
                        None => IpcResponse::err(req.request_id, format!("Unknown task_id '{tid}'")),
                    },
                    None => {
                        let list: Vec<&ServiceTaskRecord> =
                            tasks.values().map(|m| &m.record).collect();
                        match serde_json::to_value(&list) {
                            Ok(val) => IpcResponse::ok(req.request_id, json!({ "tasks": val })),
                            Err(err) => IpcResponse::err(req.request_id, err.to_string()),
                        }
                    }
                }
            }
            IpcRequestKind::TaskCancel => {
                let payload: TaskCancelPayload = match serde_json::from_value(req.payload) {
                    Ok(p) => p,
                    Err(err) => {
                        return IpcResponse::err(
                            req.request_id,
                            format!("Invalid task.cancel payload: {err}"),
                        );
                    }
                };
                let mut tasks = self.tasks.lock().unwrap();
                match tasks.get_mut(&payload.task_id) {
                    Some(managed) => {
                        managed.cancelled.store(true, Ordering::Relaxed);
                        *managed.approval_response.lock().unwrap() = Some(ApprovalAction::Cancel);
                        managed.record.pending_approval = None;
                        IpcResponse::ok(
                            req.request_id,
                            json!({
                                "task_id": payload.task_id,
                                "cancellation_requested": true,
                            }),
                        )
                    }
                    None => IpcResponse::err(
                        req.request_id,
                        format!("Unknown task_id '{}'", payload.task_id),
                    ),
                }
            }
            IpcRequestKind::TaskApprove => {
                let payload: TaskApprovePayload = match serde_json::from_value(req.payload) {
                    Ok(p) => p,
                    Err(err) => {
                        return IpcResponse::err(
                            req.request_id,
                            format!("Invalid task.approve payload: {err}"),
                        );
                    }
                };
                let mut tasks = self.tasks.lock().unwrap();
                match tasks.get_mut(&payload.task_id) {
                    Some(managed) => {
                        if managed.record.pending_approval.is_none() {
                            return IpcResponse::err(
                                req.request_id,
                                format!("Task '{}' is not awaiting approval", payload.task_id),
                            );
                        }
                        *managed.approval_response.lock().unwrap() = Some(payload.decision);
                        managed.record.pending_approval = None;
                        IpcResponse::ok(
                            req.request_id,
                            json!({
                                "task_id": payload.task_id,
                                "decision": payload.decision,
                            }),
                        )
                    }
                    None => IpcResponse::err(
                        req.request_id,
                        format!("Unknown task_id '{}'", payload.task_id),
                    ),
                }
            }
            IpcRequestKind::SkillList => {
                let policy = match tool_config::status() {
                    Ok(p) => p,
                    Err(err) => return IpcResponse::err(req.request_id, err.to_string()),
                };
                let packages = discover_skill_packages().unwrap_or_default();
                let rows: Vec<_> = packages
                    .iter()
                    .map(|pkg| {
                        let check = check_skill_capabilities(&pkg.metadata, &policy);
                        json!({
                            "name": pkg.metadata.name,
                            "version": pkg.metadata.version,
                            "risk_level": pkg.metadata.risk_level,
                            "description": pkg.metadata.description,
                            "policy_status": check,
                        })
                    })
                    .collect();
                IpcResponse::ok(req.request_id, json!({ "skills": rows }))
            }
            IpcRequestKind::MemorySearch => {
                let payload: MemorySearchPayload = match serde_json::from_value(req.payload) {
                    Ok(p) => p,
                    Err(err) => {
                        return IpcResponse::err(
                            req.request_id,
                            format!("Invalid memory.search payload: {err}"),
                        );
                    }
                };
                match crate::memory::search_records(&payload.query, payload.limit.unwrap_or(10)) {
                    Ok(records) => IpcResponse::ok(req.request_id, json!({ "records": records })),
                    Err(err) => IpcResponse::err(req.request_id, err.to_string()),
                }
            }
            IpcRequestKind::VoiceSessionStart => {
                let cfg = match voice::status() {
                    Ok(c) => c,
                    Err(err) => return IpcResponse::err(req.request_id, err.to_string()),
                };
                let overlay = {
                    let mut vm = self.voice_session.lock().unwrap();
                    vm.set_muted(cfg.muted);
                    if let Err(err) = vm.start_listening(cfg.stt_enabled) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                    vm.overlay_state()
                };
                self.voice_stop_recording.store(false, Ordering::Relaxed);
                if !self.voice_busy.swap(true, Ordering::SeqCst) {
                    let state_ref = Arc::clone(self);
                    tokio::spawn(async move {
                        run_push_to_talk_capture(state_ref).await;
                    });
                }
                IpcResponse::ok(req.request_id, json!({ "overlay": overlay }))
            }
            IpcRequestKind::VoiceSessionStop => {
                self.voice_stop_recording.store(true, Ordering::Relaxed);
                let mut vm = self.voice_session.lock().unwrap();
                if !self.voice_busy.load(Ordering::Relaxed) {
                    vm.stop();
                }
                IpcResponse::ok(req.request_id, json!({ "overlay": vm.overlay_state() }))
            }
            IpcRequestKind::VoiceStatus => {
                let vm = self.voice_session.lock().unwrap();
                let caps = voice::pipeline::detect_voice_capabilities();
                IpcResponse::ok(
                    req.request_id,
                    json!({
                        "overlay": vm.overlay_state(),
                        "capabilities": caps,
                    }),
                )
            }
            IpcRequestKind::VoiceConfigSet => {
                let payload: VoiceConfigSetPayload = match serde_json::from_value(req.payload) {
                    Ok(p) => p,
                    Err(err) => {
                        return IpcResponse::err(
                            req.request_id,
                            format!("Invalid voice.config.set payload: {err}"),
                        );
                    }
                };
                if let Some(v) = payload.stt_enabled {
                    if let Err(err) = voice::set_stt_enabled(v) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                }
                if let Some(v) = payload.tts_enabled {
                    if let Err(err) = voice::set_tts_enabled(v) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                }
                if let Some(v) = payload.wake_enabled {
                    if let Err(err) = voice::set_wake_enabled(v) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                }
                if let Some(v) = payload.muted {
                    if let Err(err) = voice::set_muted(v) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                    if v {
                        self.voice_stop_recording.store(true, Ordering::Relaxed);
                    }
                    let mut vm = self.voice_session.lock().unwrap();
                    vm.set_muted(v);
                }
                match voice::status() {
                    Ok(cfg) => IpcResponse::ok(req.request_id, json!({ "config": cfg })),
                    Err(err) => IpcResponse::err(req.request_id, err.to_string()),
                }
            }
            IpcRequestKind::DashboardSnapshot => {
                let tasks = self.tasks.lock().unwrap();
                let task_list: Vec<&ServiceTaskRecord> =
                    tasks.values().map(|m| &m.record).collect();
                let active_tasks = task_list
                    .iter()
                    .filter(|t| {
                        !matches!(
                            t.state,
                            TaskState::Verified
                                | TaskState::Partial
                                | TaskState::Failed
                                | TaskState::Cancelled
                        )
                    })
                    .count();
                let mem_stats = crate::memory::stats().ok();
                let policy_rows: Vec<_> = tool_config::status()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(id, mode)| json!({ "tool": id.as_str(), "mode": mode.as_str() }))
                    .collect();
                let policy = tool_config::status().unwrap_or_default();
                let skills: Vec<_> = discover_skill_packages()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|pkg| {
                        let check = check_skill_capabilities(&pkg.metadata, &policy);
                        json!({
                            "name": pkg.metadata.name,
                            "version": pkg.metadata.version,
                            "risk_level": pkg.metadata.risk_level,
                            "description": pkg.metadata.description,
                            "capabilities": pkg.metadata.capabilities,
                            "policy_status": check,
                        })
                    })
                    .collect();
                let vm = self.voice_session.lock().unwrap();
                let voice_cfg = voice::status().ok();
                IpcResponse::ok(
                    req.request_id,
                    json!({
                        "service": {
                            "status": "ok",
                            "pid": std::process::id(),
                            "uptime_seconds": self.started.elapsed().as_secs(),
                            "active_tasks": active_tasks,
                            "total_tasks": task_list.len(),
                            "model": self.model,
                        },
                        "tasks": task_list,
                        "skills": skills,
                        "memory_stats": mem_stats,
                        "policies": policy_rows,
                        "voice": {
                            "config": voice_cfg,
                            "overlay": vm.overlay_state(),
                            "capabilities": voice::pipeline::detect_voice_capabilities(),
                        },
                        "platform": crate::agent::surfaces::platform_compatibility_matrix(),
                        "cloud_learning": {
                            "enabled": crate::learning::status().map(|c| c.enabled).unwrap_or(false),
                            "pending_uploads": crate::learning::preview_queue().map(|q| q.len()).unwrap_or(0),
                            "status": if crate::learning::status().map(|c| c.enabled).unwrap_or(false) {
                                "enabled_opt_in"
                            } else {
                                "disabled_by_default"
                            }
                        }
                    }),
                )
            }
            IpcRequestKind::ServiceShutdown => {
                // Cancel any active tasks gracefully.
                let tasks = self.tasks.lock().unwrap();
                for managed in tasks.values() {
                    managed.cancelled.store(true, Ordering::Relaxed);
                }
                self.voice_stop_recording.store(true, Ordering::Relaxed);
                self.shutdown.store(true, Ordering::Relaxed);
                IpcResponse::ok(req.request_id, json!({ "shutting_down": true }))
            }
        }
    }
}

async fn run_service_task(
    state: Arc<ServiceState>,
    task_id: String,
    payload: TaskSubmitPayload,
    cancelled: Arc<AtomicBool>,
    approval_response: Arc<Mutex<Option<ApprovalAction>>>,
) {
    let settings = match Settings::from_values(&state.llama_url, &state.model) {
        Ok(s) => s,
        Err(err) => {
            mark_task_failed(&state, &task_id, format!("Invalid model settings: {err}"));
            return;
        }
    };
    let egress_policy = if payload.cloud_opt_in.unwrap_or(false) {
        EgressPolicy::CloudOptIn {
            allow_task_text: true,
            allow_redacted_snapshots: true,
            allow_screenshots: false,
        }
    } else {
        EgressPolicy::LocalOnly
    };
    let provider = match OpenAiCompatibleProvider::new(settings, egress_policy) {
        Ok(p) => p,
        Err(err) => {
            mark_task_failed(&state, &task_id, format!("Provider init failed: {err}"));
            return;
        }
    };

    let policy = tool_config::status().unwrap_or_default();
    let packages = discover_skill_packages().unwrap_or_default();
    let model_for_retrieval = Settings::from_values(&state.llama_url, &state.model)
        .ok()
        .and_then(|s| ModelClient::new(s).ok());
    let retrieved_v2 = retrieve_skills_v2(
        &payload.task,
        &packages,
        model_for_retrieval.as_ref(),
        &policy,
        3,
    )
    .await;

    let mut selected_skills = Vec::new();
    let mut selected_packages = Vec::new();
    let mut loaded_bodies = Vec::new();
    for item in retrieved_v2 {
        if item.capability_check.is_allowed() {
            if let Ok(body) = load_skill_body(&item.package) {
                selected_skills.push(format!(
                    "{}@{} (score={:.2})",
                    item.package.metadata.name, item.package.metadata.version, item.score
                ));
                selected_packages.push(item.package);
                loaded_bodies.push(body);
            }
        }
    }

    let budget = LoopBudget {
        max_steps: payload.max_steps.unwrap_or(12).max(1),
        max_wall_clock: Duration::from_secs(payload.max_seconds.unwrap_or(120).max(1)),
        max_total_tokens: payload.max_tokens.unwrap_or(32_000).max(1),
        max_invalid_tool_calls: 3,
        max_replans: 2,
        max_consecutive_errors: 2,
    };

    let allow_ui_observation = policy
        .iter()
        .find(|(id, _)| *id == ToolId::UiObserve)
        .map(|(_, mode)| *mode != ToolApprovalMode::Disabled)
        .unwrap_or(false);
    let verifier = RuntimeTaskVerifier {
        allow_ui_observation,
    };
    let mut clarifier = ServiceClarifier;
    let mut policy_gate = ServicePolicyGate {
        state: Arc::clone(&state),
        task_id: task_id.clone(),
        cancelled: Arc::clone(&cancelled),
        approval_response,
    };
    let mut executor = ServiceToolExecutor {
        desktop: PlatformDesktopAdapter,
        selected_skills: selected_packages,
        snapshots: SnapshotRegistry::default(),
    };

    match run_agent_loop(
        task_id.clone(),
        &payload.task,
        selected_skills,
        &loaded_bodies,
        &provider,
        &mut policy_gate,
        &mut executor,
        &verifier,
        &mut clarifier,
        budget,
        cancelled,
    )
    .await
    {
        Ok(report) => {
            let _ = append_audit_entries(&report.audit_entries);
            let mut tasks = state.tasks.lock().unwrap();
            if let Some(managed) = tasks.get_mut(&task_id) {
                managed.record.state = report.final_state;
                managed.record.pending_approval = None;
                managed.record.report = Some(report);
            }
        }
        Err(err) => {
            mark_task_failed(&state, &task_id, err.to_string());
        }
    }
}

fn mark_task_failed(state: &ServiceState, task_id: &str, message: String) {
    let mut tasks = state.tasks.lock().unwrap();
    if let Some(managed) = tasks.get_mut(task_id) {
        managed.record.state = TaskState::Failed;
        managed.record.pending_approval = None;
        managed.record.report = Some(AgentReport {
            task_id: task_id.to_owned(),
            provider_id: "service".to_owned(),
            final_state: TaskState::Failed,
            state_history: vec![TaskState::Failed],
            summary: message.clone(),
            reason: Some(message),
            pending_question: None,
            steps_executed: 0,
            replan_count: 0,
            compactions_triggered: 0,
            tokens_used: 0,
            elapsed_ms: 0,
            last_gateway_meta: None,
            selected_skills: vec![],
            verification_evidence: vec![],
            trace: crate::trace::ExecutionTrace::new(),
            audit_entries: vec![],
        });
    }
}

struct ServicePolicyGate {
    state: Arc<ServiceState>,
    task_id: String,
    cancelled: Arc<AtomicBool>,
    approval_response: Arc<Mutex<Option<ApprovalAction>>>,
}

impl ToolPolicyGate for ServicePolicyGate {
    fn authorize(&mut self, call: &ValidatedToolCall, risk: RiskLevel) -> Result<AuditDecision> {
        let Some(tool_id) = call.tool_id() else {
            return Ok(AuditDecision::Allowed);
        };
        let mode = tool_config::status()?
            .into_iter()
            .find(|(id, _)| *id == tool_id)
            .map(|(_, m)| m)
            .unwrap_or_else(|| tool_id.default_mode());

        match mode {
            ToolApprovalMode::Disabled => Ok(AuditDecision::DeniedByPolicy),
            ToolApprovalMode::Auto if risk != RiskLevel::High => Ok(AuditDecision::AutoApproved),
            ToolApprovalMode::Ask | ToolApprovalMode::Auto => {
                // Expose pending approval over IPC and wait for client response.
                {
                    *self.approval_response.lock().unwrap() = None;
                    let mut tasks = self.state.tasks.lock().unwrap();
                    if let Some(managed) = tasks.get_mut(&self.task_id) {
                        managed.record.state = TaskState::AwaitingApproval;
                        managed.record.pending_approval = Some(PendingApproval {
                            primitive: call.primitive_name().to_owned(),
                            risk_level: risk,
                            summary: call.sanitized_summary(),
                        });
                    }
                }
                let deadline = Instant::now() + APPROVAL_WAIT_TIMEOUT;
                loop {
                    if self.cancelled.load(Ordering::Relaxed) {
                        return Ok(AuditDecision::Cancelled);
                    }
                    if let Some(action) = self.approval_response.lock().unwrap().take() {
                        let mut tasks = self.state.tasks.lock().unwrap();
                        if let Some(managed) = tasks.get_mut(&self.task_id) {
                            managed.record.state = TaskState::Executing;
                            managed.record.pending_approval = None;
                        }
                        return Ok(match action {
                            ApprovalAction::Approve => AuditDecision::ApprovedByUser,
                            ApprovalAction::Deny => AuditDecision::DeniedByUser,
                            ApprovalAction::Cancel => AuditDecision::Cancelled,
                        });
                    }
                    if Instant::now() >= deadline {
                        let mut tasks = self.state.tasks.lock().unwrap();
                        if let Some(managed) = tasks.get_mut(&self.task_id) {
                            managed.record.pending_approval = None;
                        }
                        return Ok(AuditDecision::DeniedByUser);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

struct ServiceClarifier;

impl UserClarifier for ServiceClarifier {
    fn ask(&mut self, _question: &str, _reason: &str) -> Result<Option<String>> {
        // Non-interactive background service pauses cleanly as Partial with pending_question.
        Ok(None)
    }
}

struct ServiceToolExecutor {
    desktop: PlatformDesktopAdapter,
    selected_skills: Vec<SkillV2Package>,
    snapshots: SnapshotRegistry,
}

impl ToolExecutor for ServiceToolExecutor {
    fn execute<'a>(
        &'a mut self,
        call: &'a ValidatedToolCall,
    ) -> BoxFuture<'a, Result<ToolExecutionOutput>> {
        Box::pin(async move {
            match call {
                ValidatedToolCall::AppLaunch { application } => {
                    let pid = self.desktop.launch(*application)?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Launched {} (pid {pid}).", application.display_name()),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::AppAttach { application } => {
                    let title = desktop::attach_app(*application).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Attached to {} (title: {title}).",
                            application.display_name()
                        ),
                        verified: true,
                        egress_class: Some(EgressClass::RedactedSnapshot),
                    })
                }
                ValidatedToolCall::UiObserve { application } => {
                    let obs = desktop::observe(*application).await?;
                    Ok(ToolExecutionOutput {
                        summary: serde_json::to_string(&obs)?,
                        verified: true,
                        egress_class: Some(EgressClass::RedactedSnapshot),
                    })
                }
                ValidatedToolCall::UiSnapshot { application } => {
                    let snap_id = self.snapshots.allocate_snapshot_id();
                    let (snapshot, refs) =
                        desktop::snapshot_active_window(*application, snap_id).await?;
                    self.snapshots.register(*application, snap_id, refs);
                    Ok(ToolExecutionOutput {
                        summary: serde_json::to_string(&snapshot)?,
                        verified: true,
                        egress_class: Some(EgressClass::RedactedSnapshot),
                    })
                }
                ValidatedToolCall::UiClick {
                    application,
                    element_ref,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::click_element(*application, &entry).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Clicked {element_ref}."),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiType {
                    application,
                    element_ref,
                    text,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::type_into_element(*application, &entry, text).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Entered {} bytes into {element_ref}.", text.len()),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiKey { application, key } => {
                    desktop::press_key_chord(*application, key).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Sent key '{key}'."),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiScroll {
                    application,
                    direction,
                    amount,
                } => {
                    desktop::scroll_active_window(*application, *direction, *amount).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Scrolled {direction:?} by {amount}."),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiSelect {
                    application,
                    element_ref,
                    option,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::select_element_option(*application, &entry, option).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Selected option in {element_ref}."),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiFocus {
                    application,
                    element_ref,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::focus_element(*application, &entry).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Focused {element_ref}."),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiScreenshot { application } => {
                    let cap = desktop::capture_target_window_screenshot(*application).await?;
                    Ok(ToolExecutionOutput {
                        summary: serde_json::to_string(&cap)?,
                        verified: true,
                        egress_class: Some(EgressClass::Screenshot),
                    })
                }
                ValidatedToolCall::BrowserNavigate { url } => {
                    let pid = self.desktop.navigate(url)?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Opened Firefox (pid {pid})."),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::WorkspaceRead { path } => {
                    let content = fs::read_to_string(path)?;
                    Ok(ToolExecutionOutput {
                        summary: content,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::WorkspaceWrite { path, content } => {
                    let p = std::path::Path::new(path);
                    if p.exists() {
                        bail!("Refusing to overwrite existing file '{path}'");
                    }
                    fs::write(p, content)?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Created '{path}' ({} bytes).", content.len()),
                        verified: p.is_file(),
                        egress_class: None,
                    })
                }
                ValidatedToolCall::FsMove {
                    source,
                    destination,
                    dry_run,
                } => {
                    let msg = move_workspace_file(source, destination, *dry_run)?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: !*dry_run && std::path::Path::new(destination).is_file(),
                        egress_class: None,
                    })
                }
                ValidatedToolCall::ShellRun {
                    program,
                    args,
                    timeout_secs,
                } => {
                    let out = run_sandboxed_shell(program, args, *timeout_secs).await?;
                    Ok(ToolExecutionOutput {
                        summary: out,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::NetFetch { url } => {
                    let body = fetch_readonly_url(url).await?;
                    Ok(ToolExecutionOutput {
                        summary: body,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::McpCall { server, tool, args } => {
                    let cfg = crate::mcp::get_server(server)?;
                    let res = crate::mcp::call_tool(&cfg, tool, args.clone()).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "UNTRUSTED_MCP_OUTPUT ({server}/{tool}): {}",
                            serde_json::to_string(&res)?
                        ),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::SkillReadReference { skill, reference } => {
                    let pkg = self
                        .selected_skills
                        .iter()
                        .find(|p| p.metadata.name == *skill)
                        .with_context(|| format!("Skill '{skill}' not loaded"))?;
                    let content = read_skill_reference(pkg, reference)?;
                    Ok(ToolExecutionOutput {
                        summary: content,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::RecipeRun { .. } => {
                    bail!("recipe.run over background service IPC requires interactive CLI runner")
                }
                ValidatedToolCall::TaskAskUser { question, .. } => Ok(ToolExecutionOutput {
                    summary: question.clone(),
                    verified: false,
                    egress_class: None,
                }),
                ValidatedToolCall::TaskComplete { summary } => Ok(ToolExecutionOutput {
                    summary: summary.clone(),
                    verified: false,
                    egress_class: None,
                }),
            }
        })
    }
}

/// Start the user-session Unix domain socket IPC server until `shutdown` or Ctrl+C.
#[cfg(unix)]
pub async fn serve_uds(config: ServiceConfig, shutdown: Arc<AtomicBool>) -> Result<()> {
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    let sock_dir = config
        .socket_path
        .parent()
        .context("Socket path has no parent directory")?;
    ensure_private_directory(sock_dir, "service socket")?;

    if config.socket_path.exists() {
        fs::remove_file(&config.socket_path).with_context(|| {
            format!(
                "Could not remove stale socket file {}",
                config.socket_path.display()
            )
        })?;
    }

    let listener = UnixListener::bind(&config.socket_path).with_context(|| {
        format!(
            "Could not bind Unix domain socket at {}",
            config.socket_path.display()
        )
    })?;
    fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o600))
        .context("Could not set 0600 permissions on IPC socket")?;
    listener.set_nonblocking(true)?;
    let auth_token = write_fresh_auth_token(&config.token_path)?;

    let state = Arc::new(ServiceState::new(
        auth_token,
        config.llama_url,
        config.model,
        Arc::clone(&shutdown),
    ));

    let ctrl_c_flag = Arc::clone(&shutdown);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c_flag.store(true, Ordering::Relaxed);
        }
    });

    // Spawn optional background wake-word loop (active only when wake_enabled && stt_enabled && !muted).
    let wake_state = Arc::clone(&state);
    let wake_shutdown = Arc::clone(&shutdown);
    tokio::spawn(async move {
        run_background_wake_loop(wake_state, wake_shutdown).await;
    });

    eprintln!(
        "ForgeOS background service listening on {} (pid {}).",
        config.socket_path.display(),
        std::process::id()
    );

    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _addr)) => {
                let state_ref = Arc::clone(&state);
                let handle = tokio::runtime::Handle::current();
                tokio::task::spawn_blocking(move || {
                    let _guard = handle.enter();
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    let response = match reader.read_line(&mut line) {
                        Ok(0) => return,
                        Ok(n) if n > MAX_IPC_MESSAGE_BYTES => {
                            IpcResponse::err("unknown", "IPC request exceeds maximum byte limit")
                        }
                        Ok(_) => match parse_request_line(line.trim()) {
                            Ok(req) => state_ref.handle_request(req),
                            Err(err) => IpcResponse::err("unknown", err.to_string()),
                        },
                        Err(err) => IpcResponse::err("unknown", format!("IPC read error: {err}")),
                    };
                    if let Ok(mut bytes) = serde_json::to_vec(&response) {
                        bytes.push(b'\n');
                        let _ = stream.write_all(&bytes);
                        let _ = stream.flush();
                    }
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => {
                eprintln!("IPC accept error: {err}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    let _ = fs::remove_file(&config.socket_path);
    let _ = fs::remove_file(&config.token_path);
    eprintln!("ForgeOS background service stopped cleanly.");
    Ok(())
}

#[cfg(not(unix))]
pub async fn serve_uds(_config: ServiceConfig, _shutdown: Arc<AtomicBool>) -> Result<()> {
    bail!("Unix domain socket background service is currently supported only on Unix platforms")
}

/// Push-to-talk capture triggered by `voice.session.start`.
/// Records up to 8 seconds (stopping immediately on `voice.session.stop`), transcribes via
/// `lfm3-audio-2b`, and exposes the editable transcript on `VoiceSessionMachine` for the UI.
async fn run_push_to_talk_capture(state: Arc<ServiceState>) {
    let stop_flag = Arc::clone(&state.voice_stop_recording);
    let rec = tokio::task::spawn_blocking(move || {
        record_ephemeral_wav(Duration::from_secs(8), &stop_flag)
    })
    .await;

    let audio = match rec {
        Ok(Ok(a)) => a,
        Ok(Err(err)) => {
            eprintln!("Push-to-talk capture error: {err}");
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Error);
            state.voice_busy.store(false, Ordering::SeqCst);
            return;
        }
        Err(_) => {
            state.voice_session.lock().unwrap().stop();
            state.voice_busy.store(false, Ordering::SeqCst);
            return;
        }
    };

    state
        .voice_session
        .lock()
        .unwrap()
        .transition(VoiceSessionState::Transcribing);

    let stt_result = async {
        let settings = Settings::from_values(&state.llama_url, &state.model)?;
        let stt = GatewaySttAdapter::new(settings.base_url, settings.api_key, None)?;
        stt.transcribe(audio).await
    }
    .await;

    match stt_result {
        Ok(transcript) if !transcript.text.is_empty() => {
            let mut vm = state.voice_session.lock().unwrap();
            let _ = vm.submit_transcript(transcript.text);
            vm.transition(VoiceSessionState::Complete);
        }
        Ok(_) => {
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Idle);
        }
        Err(err) => {
            eprintln!("Push-to-talk STT error: {err}");
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Error);
        }
    }
    state.voice_busy.store(false, Ordering::SeqCst);
}

/// Background rolling wake-word loop ("Hey Forge").
/// Only captures audio when `wake_enabled && stt_enabled && !muted` and no push-to-talk session is active.
/// Wake detection never bypasses tool approval policies.
async fn run_background_wake_loop(state: Arc<ServiceState>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Relaxed) {
        let cfg = match voice::status() {
            Ok(c) => c,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };

        if !cfg.wake_enabled
            || !cfg.stt_enabled
            || cfg.muted
            || state.voice_busy.load(Ordering::Relaxed)
        {
            tokio::time::sleep(Duration::from_millis(400)).await;
            continue;
        }

        if state.voice_busy.swap(true, Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }

        let stop_flag = Arc::clone(&state.voice_stop_recording);
        stop_flag.store(false, Ordering::Relaxed);
        let rec_stop = Arc::clone(&stop_flag);
        let clip = tokio::task::spawn_blocking(move || {
            record_ephemeral_wav(Duration::from_millis(2500), &rec_stop)
        })
        .await;

        let audio = match clip {
            Ok(Ok(a)) => a,
            _ => {
                state.voice_busy.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };

        let settings = match Settings::from_values(&state.llama_url, &state.model) {
            Ok(s) => s,
            Err(_) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let stt = match GatewaySttAdapter::new(settings.base_url.clone(), settings.api_key.clone(), None) {
            Ok(s) => s,
            Err(_) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        let transcript = match stt.transcribe(audio).await {
            Ok(t) => t,
            Err(_) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };

        let Some(inline_command) = match_wake_phrase(&transcript.text, &cfg.wake_phrase) else {
            state.voice_busy.store(false, Ordering::SeqCst);
            continue;
        };

        // Wake phrase detected!
        {
            let mut vm = state.voice_session.lock().unwrap();
            let _ = vm.on_wake_detected(cfg.wake_enabled, cfg.stt_enabled);
        }

        let command_text = if !inline_command.trim().is_empty() {
            inline_command
        } else {
            if cfg.tts_enabled {
                speak_reply_best_effort(&settings, "Listening.").await;
            }
            let cmd_stop = Arc::clone(&stop_flag);
            cmd_stop.store(false, Ordering::Relaxed);
            let cmd_clip = tokio::task::spawn_blocking(move || {
                record_ephemeral_wav(Duration::from_secs(5), &cmd_stop)
            })
            .await;
            state
                .voice_session
                .lock()
                .unwrap()
                .transition(VoiceSessionState::Transcribing);
            match cmd_clip {
                Ok(Ok(cmd_audio)) => match stt.transcribe(cmd_audio).await {
                    Ok(t) => t.text,
                    Err(_) => String::new(),
                },
                _ => String::new(),
            }
        };

        if !command_text.trim().is_empty() {
            {
                let mut vm = state.voice_session.lock().unwrap();
                let _ = vm.submit_transcript(command_text.clone());
            }
            match state.submit_task_internal(TaskSubmitPayload {
                task: command_text,
                max_steps: None,
                max_seconds: None,
                max_tokens: None,
                cloud_opt_in: Some(false),
            }) {
                Ok(task_id) => {
                    eprintln!("Wake phrase triggered background task {task_id}.");
                }
                Err(err) => {
                    eprintln!("Wake phrase task rejected by service resource limit: {err}");
                }
            }
            if cfg.tts_enabled {
                state
                    .voice_session
                    .lock()
                    .unwrap()
                    .transition(VoiceSessionState::Speaking);
                speak_reply_best_effort(&settings, "Working on your request.").await;
            }
        }

        state
            .voice_session
            .lock()
            .unwrap()
            .transition(VoiceSessionState::Idle);
        state.voice_busy.store(false, Ordering::SeqCst);
    }
}

async fn speak_reply_best_effort(settings: &Settings, text: &str) {
    if let Ok(gw) = GatewayTtsAdapter::new(settings.base_url.clone(), settings.api_key.clone(), None)
    {
        if gw.synthesize(text).await.is_ok() {
            return;
        }
    }
    let _ = LocalSystemTts.synthesize(text).await;
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::AtomicBool,
        Arc, Mutex,
    };

    use crate::{
        agent::state::TaskState,
        service::protocol::{IpcRequest, IpcRequestKind, TaskSubmitPayload, IPC_PROTOCOL_VERSION},
    };

    use super::{
        ManagedTask, ServiceState, ServiceTaskRecord, MAX_CONCURRENT_TASKS,
    };

    #[test]
    fn enforces_max_concurrent_tasks_limit() {
        let state = Arc::new(ServiceState::new(
            "secret-token".to_owned(),
            "http://127.0.0.1:8080".to_owned(),
            "llama-3.2-1b".to_owned(),
            Arc::new(AtomicBool::new(false)),
        ));
        {
            let mut tasks = state.tasks.lock().unwrap();
            for i in 0..MAX_CONCURRENT_TASKS {
                tasks.insert(
                    format!("svc-active-{i}"),
                    ManagedTask {
                        record: ServiceTaskRecord {
                            task_id: format!("svc-active-{i}"),
                            state: TaskState::Executing,
                            created_unix_seconds: 100 + i as u64,
                            pending_approval: None,
                            report: None,
                        },
                        cancelled: Arc::new(AtomicBool::new(false)),
                        approval_response: Arc::new(Mutex::new(None)),
                    },
                );
            }
        }

        let req = IpcRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: "req-limit".to_owned(),
            auth_token: "secret-token".to_owned(),
            kind: IpcRequestKind::TaskSubmit,
            payload: serde_json::to_value(TaskSubmitPayload {
                task: "Open Firefox".to_owned(),
                max_steps: None,
                max_seconds: None,
                max_tokens: None,
                cloud_opt_in: None,
            })
            .unwrap(),
        };
        let resp = state.handle_request(req);
        assert!(!resp.ok);
        assert!(resp
            .error
            .unwrap_or_default()
            .contains("concurrency limit reached"));
    }
}
