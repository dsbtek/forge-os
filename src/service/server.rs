use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::json;
use tracing::{debug, error, info, info_span, warn, Instrument};

use crate::{
    observability::format_error_chain,
    agent::{
        audit::{append_audit_entries, AuditDecision},
        loop_engine::{
            run_agent_loop, ToolExecutionOutput, ToolExecutor, ToolPolicyGate, UserClarifier,
        },
        queue::{LocalDurableQueue, TaskEnvelope},
        state::{AgentReport, LoopBudget, SubTaskLiveStatus, TaskState},
        supervisor::run_supervised_task,
        surfaces::{fetch_readonly_url, move_workspace_file, run_os_command, web_search},
        validator::{RiskLevel, ValidatedToolCall},
        verifier::RuntimeTaskVerifier,
        worker::{SubAgentRuntime, SubAgentRuntimeFactory},
    },
    config::{ModelProviderSelection, OrchestratorConfig, ResolvedModelConfig, Settings},
    desktop::{self, DesktopAdapter, PlatformDesktopAdapter, SnapshotRegistry},
    model::{build_model_provider, provider::BoxFuture, EgressClass, ModelClient},
    policy::tool_config::{self, ToolApprovalMode, ToolId},
    skills::v2::{
        check_skill_capabilities, discover_skill_packages, load_skill_body, read_skill_reference,
        retrieve_skills_v2, SkillV2Package,
    },
    storage::ensure_private_directory,
    voice::{
        self,
        commands::{is_voice_dismiss_phrase, parse_voice_command, voice_command_catalog, VoiceCommand},
        pipeline::{
            match_wake_phrase, record_ephemeral_wav_with_level, record_wake_chunk,
            wav_pcm_peak_rms, GatewaySttAdapter, GatewayTtsAdapter, LocalSystemTts, SpeechToText,
            TextToSpeech, VoiceSessionMachine, VoiceSessionState,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<SubTaskLiveStatus>,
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
    pub provider: ModelProviderSelection,
    pub llama_url: String,
    pub model: String,
    pub gemini_base_url: String,
    pub gemini_model: String,
}

pub struct ServiceState {
    started: Instant,
    auth_token: String,
    provider: ModelProviderSelection,
    llama_url: String,
    model: String,
    gemini_base_url: String,
    gemini_model: String,
    next_task_id: AtomicU64,
    tasks: Mutex<BTreeMap<String, ManagedTask>>,
    voice_session: Mutex<VoiceSessionMachine>,
    voice_stop_recording: Arc<AtomicBool>,
    voice_cancel_requested: Arc<AtomicBool>,
    voice_audio_level: Arc<AtomicU32>,
    voice_busy: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl ServiceState {
    pub fn new(
        auth_token: String,
        provider: ModelProviderSelection,
        llama_url: String,
        model: String,
        gemini_base_url: String,
        gemini_model: String,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        Self {
            started: Instant::now(),
            auth_token,
            provider,
            llama_url,
            model,
            gemini_base_url,
            gemini_model,
            next_task_id: AtomicU64::new(1),
            tasks: Mutex::new(BTreeMap::new()),
            voice_session: Mutex::new(VoiceSessionMachine::default()),
            voice_stop_recording: Arc::new(AtomicBool::new(false)),
            voice_cancel_requested: Arc::new(AtomicBool::new(false)),
            voice_audio_level: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            voice_busy: Arc::new(AtomicBool::new(false)),
            shutdown,
        }
    }

    fn resolve_model_config(&self) -> Result<ResolvedModelConfig> {
        ResolvedModelConfig::resolve(
            self.provider,
            &self.llama_url,
            &self.model,
            &self.gemini_base_url,
            &self.gemini_model,
        )
    }

    fn active_model_label(&self) -> String {
        self.resolve_model_config()
            .map(|cfg| cfg.display_label())
            .unwrap_or_else(|_| self.model.clone())
    }

    fn current_audio_level(&self) -> f32 {
        f32::from_bits(self.voice_audio_level.load(Ordering::Relaxed))
    }

    pub fn submit_task_internal(self: &Arc<Self>, payload: TaskSubmitPayload) -> Result<String> {
        self.submit_task_with_voice_mode(payload, false)
    }

    pub fn submit_task_with_voice_mode(
        self: &Arc<Self>,
        payload: TaskSubmitPayload,
        speak_on_complete: bool,
    ) -> Result<String> {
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
            subtasks: Vec::new(),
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
        let task_span = info_span!("service.task", task_id = %tid);
        info!(task_id = %tid, speak_on_complete, "Submitted background service task");
        tokio::spawn(
            async move {
                run_service_task(
                    state_ref,
                    tid,
                    payload,
                    cancelled,
                    approval_response,
                    speak_on_complete,
                )
                .await;
            }
            .instrument(task_span),
        );
        Ok(task_id)
    }

    fn resolve_pending_approval_by_voice(&self, decision: ApprovalAction) -> Option<String> {
        let mut tasks = self.tasks.lock().unwrap();
        let target_id = tasks
            .iter()
            .rev()
            .find(|(_, m)| m.record.pending_approval.is_some())
            .map(|(id, _)| id.clone())?;
        if let Some(managed) = tasks.get_mut(&target_id) {
            *managed.approval_response.lock().unwrap() = Some(decision);
            managed.record.pending_approval = None;
            return Some(target_id);
        }
        None
    }

    fn has_pending_approval(&self) -> bool {
        let tasks = self.tasks.lock().unwrap();
        tasks.values().any(|m| m.record.pending_approval.is_some())
    }

    fn cancel_active_tasks_by_voice(&self) -> usize {
        let mut tasks = self.tasks.lock().unwrap();
        let mut count = 0usize;
        for managed in tasks.values_mut() {
            if !is_terminal_state(managed.record.state) {
                managed.cancelled.store(true, Ordering::Relaxed);
                *managed.approval_response.lock().unwrap() = Some(ApprovalAction::Cancel);
                managed.record.pending_approval = None;
                count += 1;
            }
        }
        count
    }

    fn spoken_status_summary(&self) -> String {
        let tasks = self.tasks.lock().unwrap();
        let active: Vec<&ServiceTaskRecord> = tasks
            .values()
            .map(|m| &m.record)
            .filter(|r| !is_terminal_state(r.state))
            .collect();
        if active.is_empty() {
            if let Some(last) = tasks.values().last().map(|m| &m.record) {
                return format!(
                    "I am idle with no active tasks. The last task finished as {:?}.",
                    last.state
                );
            }
            return "I am idle and ready to help. No tasks have been run yet.".to_owned();
        }
        if let Some(ap) = active.iter().find(|r| r.pending_approval.is_some()) {
            let summary = ap
                .pending_approval
                .as_ref()
                .map(|p| p.summary.as_str())
                .unwrap_or("an action");
            return format!(
                "I have {} active task and I am waiting for your approval on: {}. Say approve, deny, or cancel.",
                active.len(),
                summary
            );
        }
        format!(
            "I am currently working on {} active task{}.",
            active.len(),
            if active.len() == 1 { "" } else { "s" }
        )
    }

    pub fn handle_request(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        let started = Instant::now();
        let kind = req.kind;
        let span = info_span!("ipc.request", request_id = %req.request_id, kind = ?kind);
        let _enter = span.enter();
        let resp = self.handle_request_inner(req);
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if !resp.ok {
            warn!(
                ok = false,
                elapsed_ms,
                error = resp.error.as_deref().unwrap_or("unknown"),
                "IPC request returned error"
            );
        } else if matches!(
            kind,
            IpcRequestKind::Health
                | IpcRequestKind::TaskStatus
                | IpcRequestKind::VoiceStatus
                | IpcRequestKind::DashboardSnapshot
        ) {
            debug!(ok = true, elapsed_ms, "IPC request completed");
        } else {
            info!(ok = true, elapsed_ms, "IPC request completed");
        }
        resp
    }

    fn handle_request_inner(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        if !constant_time_eq(req.auth_token.as_bytes(), self.auth_token.as_bytes()) {
            warn!("Rejected unauthorized IPC request");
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
                let task_id = match self.submit_task_with_voice_mode(payload, true) {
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
                self.voice_cancel_requested.store(false, Ordering::SeqCst);
                // If the background wake loop is currently holding `voice_busy`, signal it to
                // finish its current chunk early so push-to-talk can acquire the mic promptly.
                if self.voice_busy.load(Ordering::SeqCst) {
                    self.voice_stop_recording.store(true, Ordering::SeqCst);
                } else {
                    self.voice_stop_recording.store(false, Ordering::SeqCst);
                }
                let state_ref = Arc::clone(self);
                tokio::spawn(async move {
                    run_push_to_talk_capture(state_ref).await;
                });
                IpcResponse::ok(req.request_id, json!({ "overlay": overlay }))
            }
            IpcRequestKind::VoiceSessionStop => {
                self.voice_stop_recording.store(true, Ordering::SeqCst);
                let mut vm = self.voice_session.lock().unwrap();
                if self.voice_busy.load(Ordering::SeqCst)
                    && vm.state() == VoiceSessionState::Listening
                {
                    // End microphone capture immediately and show Transcribing while the captured
                    // clip is processed; a second stop (or mute) cancels transcription immediately.
                    vm.transition(VoiceSessionState::Transcribing);
                } else {
                    self.voice_cancel_requested.store(true, Ordering::SeqCst);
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
                        "overlay": vm.overlay_state_with_level(self.current_audio_level()),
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
                    info!(wake_enabled = v, "Updated wake-word setting");
                }
                if let Some(phrase) = payload.wake_phrase {
                    if let Err(err) = voice::set_wake_phrase(&phrase) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                    info!(wake_phrase = %phrase, "Updated wake phrase");
                }
                if let Some(v) = payload.muted {
                    if let Err(err) = voice::set_muted(v) {
                        return IpcResponse::err(req.request_id, err.to_string());
                    }
                    if v {
                        self.voice_stop_recording.store(true, Ordering::SeqCst);
                        self.voice_cancel_requested.store(true, Ordering::SeqCst);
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
                            "model": self.active_model_label(),
                        },
                        "tasks": task_list,
                        "skills": skills,
                        "memory_stats": mem_stats,
                        "policies": policy_rows,
                        "voice": {
                            "config": voice_cfg,
                            "overlay": vm.overlay_state_with_level(self.current_audio_level()),
                            "capabilities": voice::pipeline::detect_voice_capabilities(),
                            "commands": voice_command_catalog(),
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
    speak_on_complete: bool,
) {
    let started = Instant::now();
    info!(
        cloud_opt_in = payload.cloud_opt_in.unwrap_or(false),
        max_steps = payload.max_steps.unwrap_or(12),
        "Starting background service task"
    );
    let resolved = match state.resolve_model_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Background task failed due to invalid model settings"
            );
            mark_task_failed(&state, &task_id, format!("Invalid model settings: {err}"));
            return;
        }
    };
    let orch_cfg = OrchestratorConfig::from_env();
    let supervisor_resolved =
        resolved.with_model_override(orch_cfg.supervisor_model_override.as_deref());
    let subagent_resolved =
        resolved.with_model_override(orch_cfg.subagent_model_override.as_deref());
    let cloud_opt_in = payload.cloud_opt_in.unwrap_or(false);

    let provider = match build_model_provider(&supervisor_resolved, cloud_opt_in) {
        Ok(p) => p,
        Err(err) => {
            error!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Background task failed to initialize model provider"
            );
            mark_task_failed(&state, &task_id, format!("Provider init failed: {err}"));
            return;
        }
    };

    let policy = tool_config::status().unwrap_or_default();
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
    let approval_lock = Arc::new(Mutex::new(()));

    let run_result = if orch_cfg.enabled {
        let queue: Arc<dyn crate::agent::queue::TaskQueue> = Arc::new(LocalDurableQueue::new_default());
        let factory: Arc<dyn SubAgentRuntimeFactory> = Arc::new(ServiceSubAgentFactory {
            state: Arc::clone(&state),
            parent_task_id: task_id.clone(),
            subagent_resolved,
            cloud_opt_in,
            allow_ui_observation,
            approval_response: Arc::clone(&approval_response),
            approval_lock: Arc::clone(&approval_lock),
        });
        let mut clarifier = ServiceClarifier;
        let state_progress = Arc::clone(&state);
        let tid_progress = task_id.clone();
        let on_progress: Box<dyn FnMut(Vec<SubTaskLiveStatus>) + Send> = Box::new(move |items| {
            let mut tasks = state_progress.tasks.lock().unwrap();
            if let Some(managed) = tasks.get_mut(&tid_progress) {
                managed.record.subtasks = items;
            }
        });
        run_supervised_task(
            task_id.clone(),
            &payload.task,
            provider.as_ref(),
            queue,
            factory,
            &mut clarifier,
            budget,
            orch_cfg.max_concurrency,
            cancelled,
            on_progress,
        )
        .await
    } else {
        let packages = discover_skill_packages().unwrap_or_default();
        let model_for_retrieval = match &resolved {
            ResolvedModelConfig::Local(settings) => ModelClient::new(settings.clone()).ok(),
            ResolvedModelConfig::Gemini(_) => None,
        };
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
        let verifier = RuntimeTaskVerifier {
            allow_ui_observation,
        };
        let mut clarifier = ServiceClarifier;
        let mut policy_gate = ServicePolicyGate {
            state: Arc::clone(&state),
            task_id: task_id.clone(),
            cancelled: Arc::clone(&cancelled),
            approval_response,
            approval_lock,
        };
        let mut executor = ServiceToolExecutor {
            desktop: PlatformDesktopAdapter,
            selected_skills: selected_packages,
            snapshots: SnapshotRegistry::default(),
            cancelled: Arc::clone(&cancelled),
        };
        run_agent_loop(
            task_id.clone(),
            &payload.task,
            selected_skills,
            &loaded_bodies,
            provider.as_ref(),
            &mut policy_gate,
            &mut executor,
            &verifier,
            &mut clarifier,
            budget,
            cancelled,
        )
        .await
    };

    match run_result {
        Ok(report) => {
            if let Err(err) = append_audit_entries(&report.audit_entries) {
                warn!(
                    error = %err,
                    error_chain = %format_error_chain(&err),
                    "Failed to persist audit entries for background task"
                );
            }
            info!(
                final_state = ?report.final_state,
                steps_executed = report.steps_executed,
                tokens_used = report.tokens_used,
                elapsed_ms = started.elapsed().as_millis() as u64,
                reason = report.reason.as_deref().unwrap_or("none"),
                "Background service task finished"
            );
            let completed_record = {
                let mut tasks = state.tasks.lock().unwrap();
                if let Some(managed) = tasks.get_mut(&task_id) {
                    managed.record.state = report.final_state;
                    managed.record.pending_approval = None;
                    managed.record.report = Some(report);
                    Some(managed.record.clone())
                } else {
                    None
                }
            };
            if speak_on_complete {
                if let Some(record) = completed_record {
                    maybe_speak_supervisor_outcome(&state, &record).await;
                }
            }
        }
        Err(err) => {
            error!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                error = %err,
                error_chain = %format_error_chain(&err),
                "Background service task returned unhandled error"
            );
            mark_task_failed(&state, &task_id, err.to_string());
        }
    }
}

async fn maybe_speak_supervisor_outcome(state: &Arc<ServiceState>, record: &ServiceTaskRecord) {
    let Ok(cfg) = voice::status() else {
        return;
    };
    if !cfg.tts_enabled || cfg.muted {
        return;
    }
    if state.voice_busy.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(settings) = Settings::from_values(&state.llama_url, &state.model) {
        let reply = build_spoken_task_reply_concise(record);
        speak_and_display(state, &settings, true, &reply).await;
        let mut vm = state.voice_session.lock().unwrap();
        if vm.state() == VoiceSessionState::Speaking {
            vm.transition(VoiceSessionState::Idle);
        }
    }
    state.voice_busy.store(false, Ordering::SeqCst);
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
            subtasks: vec![],
            trace: crate::trace::ExecutionTrace::new(),
            audit_entries: vec![],
        });
    }
}

struct ServiceSubAgentFactory {
    state: Arc<ServiceState>,
    parent_task_id: String,
    subagent_resolved: ResolvedModelConfig,
    cloud_opt_in: bool,
    allow_ui_observation: bool,
    approval_response: Arc<Mutex<Option<ApprovalAction>>>,
    approval_lock: Arc<Mutex<()>>,
}

impl SubAgentRuntimeFactory for ServiceSubAgentFactory {
    fn build_runtime<'a>(
        &'a self,
        envelope: &'a TaskEnvelope,
        cancelled: Arc<AtomicBool>,
    ) -> BoxFuture<'a, Result<SubAgentRuntime>> {
        Box::pin(async move {
            let provider = build_model_provider(&self.subagent_resolved, self.cloud_opt_in)?;
            let policy = tool_config::status().unwrap_or_default();
            let packages = discover_skill_packages().unwrap_or_default();
            let model_for_retrieval = match &self.subagent_resolved {
                ResolvedModelConfig::Local(settings) => ModelClient::new(settings.clone()).ok(),
                ResolvedModelConfig::Gemini(_) => None,
            };
            let retrieved_v2 = retrieve_skills_v2(
                &envelope.instruction,
                &packages,
                model_for_retrieval.as_ref(),
                &policy,
                3,
            )
            .await;

            let mut selected_skills = Vec::new();
            let mut selected_packages = Vec::new();
            let mut loaded_skill_bodies = Vec::new();
            for item in retrieved_v2 {
                if item.capability_check.is_allowed() {
                    if let Ok(body) = load_skill_body(&item.package) {
                        selected_skills.push(format!(
                            "{}@{} (score={:.2})",
                            item.package.metadata.name, item.package.metadata.version, item.score
                        ));
                        selected_packages.push(item.package);
                        loaded_skill_bodies.push(body);
                    }
                }
            }

            Ok(SubAgentRuntime {
                provider,
                policy_gate: Box::new(ServicePolicyGate {
                    state: Arc::clone(&self.state),
                    task_id: self.parent_task_id.clone(),
                    cancelled: Arc::clone(&cancelled),
                    approval_response: Arc::clone(&self.approval_response),
                    approval_lock: Arc::clone(&self.approval_lock),
                }),
                executor: Box::new(ServiceToolExecutor {
                    desktop: PlatformDesktopAdapter,
                    selected_skills: selected_packages,
                    snapshots: SnapshotRegistry::default(),
                    cancelled,
                }),
                verifier: Box::new(RuntimeTaskVerifier {
                    allow_ui_observation: self.allow_ui_observation,
                }),
                clarifier: Box::new(ServiceClarifier),
                selected_skills,
                loaded_skill_bodies,
            })
        })
    }
}

struct ServicePolicyGate {
    state: Arc<ServiceState>,
    task_id: String,
    cancelled: Arc<AtomicBool>,
    approval_response: Arc<Mutex<Option<ApprovalAction>>>,
    approval_lock: Arc<Mutex<()>>,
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
                // Serialize approval prompts across concurrent sub-agents so only one prompt is active.
                let _approval_guard = self.approval_lock.lock().unwrap();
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
    cancelled: Arc<AtomicBool>,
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
                    command,
                    working_dir,
                    timeout_secs,
                } => {
                    let out =
                        run_os_command(command, working_dir.as_deref(), *timeout_secs).await?;
                    Ok(ToolExecutionOutput {
                        summary: out,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::WebSearch { query, max_results } => {
                    let body = web_search(query, *max_results).await?;
                    Ok(ToolExecutionOutput {
                        summary: body,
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
                ValidatedToolCall::InputTypeHuman { text, wpm } => {
                    let msg = desktop::input::type_human(text, *wpm, &self.cancelled).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputKey { key } => {
                    let msg = desktop::input::press_system_key(key).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputMouseMove { x, y, duration_ms } => {
                    let msg =
                        desktop::input::move_mouse_human(*x, *y, *duration_ms, &self.cancelled)
                            .await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputMouseClick {
                    button,
                    double_click,
                    x,
                    y,
                } => {
                    let target = match (x, y) {
                        (Some(px), Some(py)) => Some((*px, *py)),
                        _ => None,
                    };
                    let msg = desktop::input::click_mouse_human(
                        *button,
                        *double_click,
                        target,
                        &self.cancelled,
                    )
                    .await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputMouseScroll { direction, amount } => {
                    let msg = desktop::input::scroll_mouse_human(*direction, *amount).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::SkillCreateDraft {
                    name,
                    description,
                    capabilities,
                    when_to_use,
                    procedure,
                    tips_and_pitfalls,
                    success_criteria,
                    source_urls,
                } => {
                    let spec = crate::skills::v2::authoring::ResearchSkillSpec {
                        name: name.clone(),
                        description: description.clone(),
                        capabilities: capabilities.clone(),
                        when_to_use: when_to_use.clone(),
                        procedure: procedure.clone(),
                        tips_and_pitfalls: tips_and_pitfalls.clone(),
                        success_criteria: success_criteria.clone(),
                        source_urls: source_urls.clone(),
                    };
                    let md = crate::skills::v2::authoring::draft_skill_from_research(
                        &spec,
                        "2026-12-28",
                    )?;
                    let path = crate::skills::v2::authoring::save_skill_draft(name, &md)?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Created reusable v2 skill draft '{}' at {}. Promote it with `forgeos skills promote-draft {}` to activate for future tasks.",
                            name,
                            path.display(),
                            name
                        ),
                        verified: path.is_file(),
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
        config.provider,
        config.llama_url,
        config.model,
        config.gemini_base_url,
        config.gemini_model,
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

    info!(
        socket = %config.socket_path.display(),
        pid = std::process::id(),
        "ForgeOS background service listening"
    );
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
                            warn!(bytes = n, "IPC request exceeded maximum byte limit");
                            IpcResponse::err("unknown", "IPC request exceeds maximum byte limit")
                        }
                        Ok(_) => match parse_request_line(line.trim()) {
                            Ok(req) => state_ref.handle_request(req),
                            Err(err) => {
                                warn!(error = %err, "Failed to parse IPC request frame");
                                IpcResponse::err("unknown", err.to_string())
                            }
                        },
                        Err(err) => {
                            warn!(error = %err, "IPC socket read error");
                            IpcResponse::err("unknown", format!("IPC read error: {err}"))
                        }
                    };
                    if let Ok(mut bytes) = serde_json::to_vec(&response) {
                        bytes.push(b'\n');
                        if let Err(err) = stream.write_all(&bytes).and_then(|_| stream.flush()) {
                            warn!(
                                request_id = %response.request_id,
                                error = %err,
                                "Failed to write IPC response to client"
                            );
                        }
                    }
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => {
                warn!(error = %err, "IPC accept error");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    let _ = fs::remove_file(&config.socket_path);
    let _ = fs::remove_file(&config.token_path);
    info!("ForgeOS background service stopped cleanly");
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
    // Wait briefly if the background wake loop is finishing an ephemeral chunk.
    let acquire_deadline = Instant::now() + Duration::from_secs(3);
    while state.voice_busy.swap(true, Ordering::SeqCst) {
        if state.voice_cancel_requested.load(Ordering::SeqCst)
            || state.voice_session.lock().unwrap().state() != VoiceSessionState::Listening
            || Instant::now() >= acquire_deadline
        {
            if state.voice_session.lock().unwrap().state() == VoiceSessionState::Listening {
                state.voice_session.lock().unwrap().stop();
            }
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Re-check if the user already stopped/cancelled while we were waiting for the mic.
    if state.voice_cancel_requested.load(Ordering::SeqCst)
        || state.voice_session.lock().unwrap().state() != VoiceSessionState::Listening
    {
        state.voice_busy.store(false, Ordering::SeqCst);
        return;
    }

    state.voice_stop_recording.store(false, Ordering::SeqCst);
    let stop_flag = Arc::clone(&state.voice_stop_recording);
    let level_out = Arc::clone(&state.voice_audio_level);
    let rec = tokio::task::spawn_blocking(move || {
        record_ephemeral_wav_with_level(Duration::from_secs(8), &stop_flag, Some(&level_out))
    })
    .await;

    if state.voice_cancel_requested.load(Ordering::SeqCst) {
        state.voice_session.lock().unwrap().stop();
        state.voice_busy.store(false, Ordering::SeqCst);
        return;
    }

    let audio = match rec {
        Ok(Ok(a)) => a,
        Ok(Err(err)) => {
            error!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Push-to-talk audio capture failed"
            );
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Error);
            state.voice_busy.store(false, Ordering::SeqCst);
            return;
        }
        Err(err) => {
            error!(error = %err, "Push-to-talk capture worker task panicked or cancelled");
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

    let settings = match Settings::from_values(&state.llama_url, &state.model) {
        Ok(s) => s,
        Err(err) => {
            error!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Push-to-talk STT settings invalid"
            );
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Error);
            state.voice_busy.store(false, Ordering::SeqCst);
            return;
        }
    };
    let stt = match GatewaySttAdapter::new(settings.base_url.clone(), settings.api_key.clone(), None)
    {
        Ok(s) => s,
        Err(err) => {
            error!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Push-to-talk STT adapter init failed"
            );
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Error);
            state.voice_busy.store(false, Ordering::SeqCst);
            return;
        }
    };

    let stt_result = stt.transcribe(audio).await;

    if state.voice_cancel_requested.load(Ordering::SeqCst) {
        state.voice_session.lock().unwrap().stop();
        state.voice_busy.store(false, Ordering::SeqCst);
        return;
    }

    match stt_result {
        Ok(transcript) if !transcript.text.is_empty() => {
            let tts_enabled = voice::status().map(|c| c.tts_enabled).unwrap_or(false);
            let shutdown = Arc::clone(&state.shutdown);
            let stop_flag = Arc::clone(&state.voice_stop_recording);
            run_interactive_voice_loop(
                &state,
                &settings,
                &stt,
                &stop_flag,
                &shutdown,
                tts_enabled,
                Some(transcript.text),
                false,
            )
            .await;
        }
        Ok(_) => {
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Idle);
        }
        Err(err) => {
            error!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Push-to-talk STT transcription failed"
            );
            state.voice_session.lock().unwrap().transition(VoiceSessionState::Error);
        }
    }
    state.voice_busy.store(false, Ordering::SeqCst);
}

/// Background rolling wake-word loop ("Hey Forge").
/// Only captures audio when `wake_enabled && stt_enabled && !muted` and no active voice session is running.
/// Wake detection never bypasses tool approval policies.
async fn run_background_wake_loop(state: Arc<ServiceState>, shutdown: Arc<AtomicBool>) {
    const WAKE_SILENCE_RMS_THRESHOLD: f32 = 0.012;
    let mut consecutive_capture_failures: u32 = 0;
    let mut consecutive_stt_failures: u32 = 0;
    let mut logged_active = false;

    while !shutdown.load(Ordering::Relaxed) {
        let cfg = match voice::status() {
            Ok(c) => c,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };

        let wake_eligible = state
            .voice_session
            .lock()
            .unwrap()
            .state()
            .is_wake_eligible();
        if !cfg.wake_enabled
            || !cfg.stt_enabled
            || cfg.muted
            || !wake_eligible
            || state.voice_busy.load(Ordering::SeqCst)
        {
            logged_active = false;
            tokio::time::sleep(Duration::from_millis(400)).await;
            continue;
        }

        if !logged_active {
            info!(
                wake_phrase = %cfg.wake_phrase,
                tts_enabled = cfg.tts_enabled,
                "Background wake-word listener active"
            );
            logged_active = true;
        }

        if state.voice_busy.swap(true, Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }

        let stop_flag = Arc::clone(&state.voice_stop_recording);
        stop_flag.store(false, Ordering::Relaxed);
        let rec_stop = Arc::clone(&stop_flag);
        let clip = tokio::task::spawn_blocking(move || {
            record_wake_chunk(
                Duration::from_millis(2500),
                Duration::from_millis(1500),
                &rec_stop,
                None,
            )
        })
        .await;

        let audio = match clip {
            Ok(Ok(a)) => {
                consecutive_capture_failures = 0;
                a
            }
            Ok(Err(err)) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                consecutive_capture_failures = consecutive_capture_failures.saturating_add(1);
                let backoff_secs = (1u64 << consecutive_capture_failures.min(5)).min(30);
                if consecutive_capture_failures == 1 {
                    warn!(
                        error = %err,
                        backoff_secs,
                        "Wake-word audio capture failed; backing off retries"
                    );
                } else {
                    debug!(
                        consecutive_failures = consecutive_capture_failures,
                        backoff_secs,
                        error = %err,
                        "Wake-word audio capture still unavailable"
                    );
                }
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                continue;
            }
            Err(_) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        // Skip sending pure silence to STT so there is no dead-air blind gap while waiting on HTTP.
        let peak_rms = wav_pcm_peak_rms(&audio.pcm_bytes);
        if peak_rms < WAKE_SILENCE_RMS_THRESHOLD {
            state.voice_busy.store(false, Ordering::SeqCst);
            continue;
        }

        let settings = match Settings::from_values(&state.llama_url, &state.model) {
            Ok(s) => s,
            Err(err) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                warn!(
                    error = %err,
                    "Wake-word STT settings invalid; check LLAMA_BASE_URL"
                );
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        let stt = match GatewaySttAdapter::new(settings.base_url.clone(), settings.api_key.clone(), None) {
            Ok(s) => s,
            Err(err) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                warn!(
                    error = %err,
                    "Wake-word STT adapter initialization failed"
                );
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        let transcript = match stt.transcribe(audio).await {
            Ok(t) => {
                consecutive_stt_failures = 0;
                t
            }
            Err(err) => {
                state.voice_busy.store(false, Ordering::SeqCst);
                consecutive_stt_failures = consecutive_stt_failures.saturating_add(1);
                let backoff_secs = (1u64 << consecutive_stt_failures.min(4)).min(15);
                if consecutive_stt_failures == 1 {
                    warn!(
                        error = %err,
                        error_chain = %format_error_chain(&err),
                        backoff_secs,
                        "Wake-word STT transcription failed; backing off retries"
                    );
                } else {
                    debug!(
                        consecutive_failures = consecutive_stt_failures,
                        backoff_secs,
                        error = %err,
                        "Wake-word STT transcription still failing"
                    );
                }
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                continue;
            }
        };

        if !transcript.text.trim().is_empty() {
            debug!(
                transcript = %transcript.text,
                wake_phrase = %cfg.wake_phrase,
                peak_rms,
                "Wake-word listener transcribed speech"
            );
        }

        let Some(inline_command) = match_wake_phrase(&transcript.text, &cfg.wake_phrase) else {
            state.voice_busy.store(false, Ordering::SeqCst);
            continue;
        };

        info!(
            wake_phrase = %cfg.wake_phrase,
            inline_command = %inline_command,
            "Wake phrase detected"
        );

        // Wake phrase detected — raise native Ambient Overlay and run an interactive multi-turn voice session!
        state.voice_cancel_requested.store(false, Ordering::SeqCst);
        {
            let mut vm = state.voice_session.lock().unwrap();
            let _ = vm.on_wake_detected(cfg.wake_enabled, cfg.stt_enabled);
        }
        present_native_ambient_overlay();

        let initial_command = if !inline_command.trim().is_empty() {
            Some(inline_command)
        } else {
            let greeting = "Yes, I'm listening. How can I help?";
            speak_and_display(&state, &settings, cfg.tts_enabled, greeting).await;
            if state.voice_cancel_requested.load(Ordering::SeqCst)
                || shutdown.load(Ordering::Relaxed)
            {
                None
            } else {
                let captured = capture_voice_turn(
                    &state,
                    &stt,
                    &stop_flag,
                    Duration::from_secs(6),
                )
                .await;
                if captured.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    let prompt = format!(
                        "I didn't catch that. Say {} whenever you're ready.",
                        cfg.wake_phrase
                    );
                    speak_and_display(&state, &settings, cfg.tts_enabled, &prompt).await;
                    None
                } else {
                    captured
                }
            }
        };

        run_interactive_voice_loop(
            &state,
            &settings,
            &stt,
            &stop_flag,
            &shutdown,
            cfg.tts_enabled,
            initial_command,
            true,
        )
        .await;

        state.voice_busy.store(false, Ordering::SeqCst);
    }
}

/// Unified interactive voice session loop shared by wake-word triggers and push-to-talk.
/// Routes built-in voice commands directly, delegates actionable requests to the Supervisor Agent,
/// speaks Supervisor replies back via TTS, and supports hands-free voice approvals and clarifications.
#[allow(clippy::too_many_arguments)]
async fn run_interactive_voice_loop(
    state: &Arc<ServiceState>,
    settings: &Settings,
    stt: &GatewaySttAdapter,
    stop_flag: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
    tts_enabled: bool,
    mut next_command: Option<String>,
    allow_followups: bool,
) {
    const MAX_VOICE_TURNS: usize = 6;
    let mut turn = 0usize;
    let mut conversation_history: Vec<(String, String)> = Vec::new();

    while let Some(command_text) = next_command.take() {
        let trimmed = command_text.trim();
        if trimmed.is_empty()
            || state.voice_cancel_requested.load(Ordering::SeqCst)
            || shutdown.load(Ordering::Relaxed)
        {
            break;
        }

        let has_pending = state.has_pending_approval();
        let Some(cmd) = parse_voice_command(trimmed, has_pending) else {
            break;
        };

        match cmd {
            VoiceCommand::Dismiss => {
                speak_and_display(
                    state,
                    settings,
                    tts_enabled,
                    "Okay, let me know if you need anything else.",
                )
                .await;
                break;
            }
            VoiceCommand::ApprovePending => {
                let msg = match state.resolve_pending_approval_by_voice(ApprovalAction::Approve) {
                    Some(tid) => format!("Approved pending action for task {tid}."),
                    None => "There is no pending approval right now.".to_owned(),
                };
                speak_and_display(state, settings, tts_enabled, &msg).await;
                if !allow_followups {
                    break;
                }
            }
            VoiceCommand::DenyPending => {
                let msg = match state.resolve_pending_approval_by_voice(ApprovalAction::Deny) {
                    Some(tid) => format!("Denied pending action for task {tid}."),
                    None => "There is no pending approval right now.".to_owned(),
                };
                speak_and_display(state, settings, tts_enabled, &msg).await;
                if !allow_followups {
                    break;
                }
            }
            VoiceCommand::CancelActiveTasks => {
                let cancelled_count = state.cancel_active_tasks_by_voice();
                let msg = if cancelled_count == 0 {
                    "There are no active tasks to cancel.".to_owned()
                } else if cancelled_count == 1 {
                    "Cancelled the active task.".to_owned()
                } else {
                    format!("Cancelled {cancelled_count} active tasks.")
                };
                speak_and_display(state, settings, tts_enabled, &msg).await;
                break;
            }
            VoiceCommand::CheckStatus => {
                let msg = state.spoken_status_summary();
                speak_and_display(state, settings, tts_enabled, &msg).await;
            }
            VoiceCommand::MuteMic => {
                speak_and_display(state, settings, tts_enabled, "Muting microphone.").await;
                let _ = voice::set_muted(true);
                state.voice_session.lock().unwrap().set_muted(true);
                break;
            }
            VoiceCommand::RepeatLastReply => {
                let prev = state
                    .voice_session
                    .lock()
                    .unwrap()
                    .last_assistant_reply()
                    .map(str::to_owned);
                let msg = prev.unwrap_or_else(|| "I haven't said anything yet.".to_owned());
                speak_and_display(state, settings, tts_enabled, &msg).await;
            }
            VoiceCommand::VoiceHelp => {
                let msg = "You can ask me to open Firefox or LibreOffice Writer, go to a website, search the web, check git status, list files, run a command, search memory, check status, approve or deny actions, or cancel a task.";
                speak_and_display(state, settings, tts_enabled, msg).await;
            }
            VoiceCommand::MemorySearch { query } => {
                let msg = match crate::memory::search_records(&query, 3) {
                    Ok(records) if !records.is_empty() => {
                        let snippets: Vec<String> = records
                            .iter()
                            .map(|r| r.content.chars().take(90).collect::<String>())
                            .collect();
                        format!(
                            "I found {} memory record{}: {}",
                            records.len(),
                            if records.len() == 1 { "" } else { "s" },
                            snippets.join("; ")
                        )
                    }
                    Ok(_) => format!("I didn't find anything in memory matching {query}."),
                    Err(err) => format!("Memory search failed: {err}"),
                };
                speak_and_display(state, settings, tts_enabled, &msg).await;
            }
            VoiceCommand::SupervisorTask {
                instruction,
                acknowledgement,
            } => {
                {
                    let mut vm = state.voice_session.lock().unwrap();
                    let _ = vm.submit_transcript(trimmed.to_owned());
                    vm.set_assistant_reply(Some(acknowledgement.clone()));
                }
                if tts_enabled {
                    speak_and_display(state, settings, true, &acknowledgement).await;
                }

                // Include brief prior voice turns so follow-up questions keep context.
                let task_text = if conversation_history.is_empty() {
                    instruction.clone()
                } else {
                    let context_lines: Vec<String> = conversation_history
                        .iter()
                        .rev()
                        .take(3)
                        .rev()
                        .map(|(u, a)| format!("User: {u}\nSupervisor: {a}"))
                        .collect();
                    format!(
                        "Recent voice conversation context:\n{}\n\nCurrent user request:\n{}",
                        context_lines.join("\n"),
                        instruction
                    )
                };

                let submitted_id = match state.submit_task_with_voice_mode(
                    TaskSubmitPayload {
                        task: task_text,
                        max_steps: None,
                        max_seconds: None,
                        max_tokens: None,
                        cloud_opt_in: Some(false),
                    },
                    false,
                ) {
                    Ok(task_id) => {
                        info!(task_id = %task_id, "Voice command triggered supervisor task");
                        Some(task_id)
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "Voice task rejected by service resource limit"
                        );
                        speak_and_display(
                            state,
                            settings,
                            tts_enabled,
                            "I'm busy with other tasks right now. Please try again in a moment.",
                        )
                        .await;
                        None
                    }
                };

                let Some(task_id) = submitted_id else {
                    break;
                };

                // Wait for task outcome, handling interactive voice approvals inline.
                let final_record = loop {
                    let Some(record) = wait_for_voice_task_outcome(state, &task_id, shutdown).await
                    else {
                        break None;
                    };

                    if record.state == TaskState::AwaitingApproval {
                        let prompt = build_spoken_task_reply(&record);
                        speak_and_display(state, settings, tts_enabled, &prompt).await;
                        let spoken_decision =
                            capture_voice_turn(state, stt, stop_flag, Duration::from_secs(6)).await;
                        match spoken_decision
                            .as_deref()
                            .and_then(|t| parse_voice_command(t, true))
                        {
                            Some(VoiceCommand::ApprovePending) => {
                                state.resolve_pending_approval_by_voice(ApprovalAction::Approve);
                                speak_and_display(
                                    state,
                                    settings,
                                    tts_enabled,
                                    "Approved. Continuing.",
                                )
                                .await;
                                continue;
                            }
                            Some(VoiceCommand::DenyPending) => {
                                state.resolve_pending_approval_by_voice(ApprovalAction::Deny);
                                speak_and_display(state, settings, tts_enabled, "Denied.").await;
                                continue;
                            }
                            Some(VoiceCommand::CancelActiveTasks) => {
                                state.resolve_pending_approval_by_voice(ApprovalAction::Cancel);
                                speak_and_display(state, settings, tts_enabled, "Task cancelled.")
                                    .await;
                                break None;
                            }
                            _ => {
                                speak_and_display(
                                    state,
                                    settings,
                                    tts_enabled,
                                    "You can approve or deny in the overlay when ready.",
                                )
                                .await;
                                state
                                    .voice_session
                                    .lock()
                                    .unwrap()
                                    .transition(VoiceSessionState::AwaitingApproval);
                                break None;
                            }
                        }
                    }

                    break Some(record);
                };

                let Some(record) = final_record else {
                    break;
                };

                // If the supervisor asked a clarifying question, speak it and listen for the user's answer.
                if let Some(question) = record
                    .report
                    .as_ref()
                    .and_then(|r| r.pending_question.as_deref())
                    .map(str::trim)
                    .filter(|q| !q.is_empty())
                {
                    speak_and_display(state, settings, tts_enabled, question).await;
                    conversation_history.push((trimmed.to_owned(), question.to_owned()));
                    let answer =
                        capture_voice_turn(state, stt, stop_flag, Duration::from_secs(6)).await;
                    if let Some(ans) = answer.filter(|a| !a.trim().is_empty()) {
                        next_command = Some(ans);
                        turn += 1;
                        if turn < MAX_VOICE_TURNS {
                            continue;
                        }
                    }
                    break;
                }

                let reply = if allow_followups {
                    build_spoken_task_reply(&record)
                } else {
                    build_spoken_task_reply_concise(&record)
                };
                speak_and_display(state, settings, tts_enabled, &reply).await;
                conversation_history.push((trimmed.to_owned(), reply));
            }
        }

        turn += 1;
        if !allow_followups
            || turn >= MAX_VOICE_TURNS
            || state.voice_cancel_requested.load(Ordering::SeqCst)
            || shutdown.load(Ordering::Relaxed)
        {
            break;
        }

        // Open a brief interactive follow-up window so the user can give another command
        // without repeating the wake phrase.
        {
            let mut vm = state.voice_session.lock().unwrap();
            vm.set_assistant_reply(Some(
                "Listening for a follow-up (or stay silent to finish)...".to_owned(),
            ));
        }
        let followup = capture_voice_turn(state, stt, stop_flag, Duration::from_secs(5)).await;
        if let Some(text) = followup {
            if !text.trim().is_empty() {
                next_command = Some(text);
            }
        }
    }

    let mut vm = state.voice_session.lock().unwrap();
    if vm.state() != VoiceSessionState::AwaitingApproval {
        vm.transition(VoiceSessionState::Idle);
    }
}

async fn speak_and_display(
    state: &Arc<ServiceState>,
    settings: &Settings,
    tts_enabled: bool,
    text: &str,
) {
    {
        let mut vm = state.voice_session.lock().unwrap();
        vm.set_assistant_reply(Some(text.to_owned()));
        vm.transition(VoiceSessionState::Speaking);
    }
    eprintln!("ForgeOS (voice): {text}");
    if tts_enabled {
        speak_reply_best_effort(settings, text).await;
    }
}

async fn capture_voice_turn(
    state: &Arc<ServiceState>,
    stt: &GatewaySttAdapter,
    stop_flag: &Arc<AtomicBool>,
    duration: Duration,
) -> Option<String> {
    {
        let mut vm = state.voice_session.lock().unwrap();
        vm.transition(VoiceSessionState::Listening);
    }
    let cmd_stop = Arc::clone(stop_flag);
    cmd_stop.store(false, Ordering::SeqCst);
    let level_out = Arc::clone(&state.voice_audio_level);
    let cmd_clip = tokio::task::spawn_blocking(move || {
        record_ephemeral_wav_with_level(duration, &cmd_stop, Some(&level_out))
    })
    .await;
    if state.voice_cancel_requested.load(Ordering::SeqCst) {
        return None;
    }
    {
        let mut vm = state.voice_session.lock().unwrap();
        vm.transition(VoiceSessionState::Transcribing);
    }
    match cmd_clip {
        Ok(Ok(cmd_audio)) => match stt.transcribe(cmd_audio).await {
            Ok(t) => Some(t.text),
            Err(err) => {
                warn!(
                    error = %err,
                    error_chain = %format_error_chain(&err),
                    "Voice turn STT transcription failed"
                );
                None
            }
        },
        Ok(Err(err)) => {
            warn!(
                error = %err,
                error_chain = %format_error_chain(&err),
                "Voice turn audio capture failed"
            );
            None
        }
        Err(err) => {
            warn!(error = %err, "Voice turn capture task join failed");
            None
        }
    }
}

async fn wait_for_voice_task_outcome(
    state: &Arc<ServiceState>,
    task_id: &str,
    shutdown: &Arc<AtomicBool>,
) -> Option<ServiceTaskRecord> {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline
        && !shutdown.load(Ordering::Relaxed)
        && !state.voice_cancel_requested.load(Ordering::SeqCst)
    {
        let snapshot = {
            let tasks = state.tasks.lock().unwrap();
            tasks.get(task_id).map(|m| m.record.clone())
        };
        let record = snapshot?;
        match record.state {
            TaskState::Planning | TaskState::SelectingSkills => {
                state
                    .voice_session
                    .lock()
                    .unwrap()
                    .transition(VoiceSessionState::Planning);
            }
            TaskState::Executing => {
                state
                    .voice_session
                    .lock()
                    .unwrap()
                    .transition(VoiceSessionState::Executing);
            }
            TaskState::Verifying => {
                state
                    .voice_session
                    .lock()
                    .unwrap()
                    .transition(VoiceSessionState::Verifying);
            }
            TaskState::AwaitingApproval
            | TaskState::Verified
            | TaskState::Partial
            | TaskState::Failed
            | TaskState::Cancelled => {
                return Some(record);
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    None
}

fn build_spoken_task_reply_concise(record: &ServiceTaskRecord) -> String {
    let truncate = |s: &str| -> String {
        let cleaned = s.trim();
        let mut out: String = cleaned.chars().take(320).collect();
        if cleaned.chars().count() > 320 {
            out.push_str("...");
        }
        out
    };
    match record.state {
        TaskState::AwaitingApproval => {
            if let Some(ap) = &record.pending_approval {
                format!(
                    "I need your approval before continuing: {}. Say approve, deny, or cancel.",
                    truncate(&ap.summary)
                )
            } else {
                "I need your approval before continuing. Say approve, deny, or cancel.".to_owned()
            }
        }
        TaskState::Verified => {
            if let Some(rep) = &record.report {
                if !rep.summary.trim().is_empty() {
                    return truncate(&rep.summary);
                }
            }
            "Done.".to_owned()
        }
        TaskState::Partial => {
            if let Some(rep) = &record.report {
                if let Some(q) = &rep.pending_question {
                    return truncate(q);
                }
                if !rep.summary.trim().is_empty() {
                    return format!("Partially completed. {}", truncate(&rep.summary));
                }
            }
            "I partially completed that.".to_owned()
        }
        TaskState::Failed => {
            if let Some(rep) = &record.report {
                if !rep.summary.trim().is_empty() {
                    return format!("I ran into an issue: {}", truncate(&rep.summary));
                }
            }
            "I couldn't complete that request.".to_owned()
        }
        TaskState::Cancelled => "Task cancelled.".to_owned(),
        _ => "Working on your request.".to_owned(),
    }
}

fn build_spoken_task_reply(record: &ServiceTaskRecord) -> String {
    let truncate = |s: &str| -> String {
        let cleaned = s.trim();
        let mut out: String = cleaned.chars().take(240).collect();
        if cleaned.chars().count() > 240 {
            out.push_str("...");
        }
        out
    };
    match record.state {
        TaskState::AwaitingApproval => {
            if let Some(ap) = &record.pending_approval {
                format!(
                    "I need your approval before continuing: {}. Say approve, deny, or cancel.",
                    truncate(&ap.summary)
                )
            } else {
                "I need your approval before continuing. Say approve, deny, or cancel.".to_owned()
            }
        }
        TaskState::Verified => {
            if let Some(rep) = &record.report {
                if !rep.summary.trim().is_empty() {
                    return format!("Done. {} Anything else?", truncate(&rep.summary));
                }
            }
            "Done. Anything else?".to_owned()
        }
        TaskState::Partial => {
            if let Some(rep) = &record.report {
                if let Some(q) = &rep.pending_question {
                    return truncate(q);
                }
                if !rep.summary.trim().is_empty() {
                    return format!("Partially completed. {} Anything else?", truncate(&rep.summary));
                }
            }
            "I partially completed that. Would you like to try something else?".to_owned()
        }
        TaskState::Failed => {
            if let Some(rep) = &record.report {
                if !rep.summary.trim().is_empty() {
                    return format!("I ran into an issue: {} Anything else?", truncate(&rep.summary));
                }
            }
            "I couldn't complete that request. Would you like to try again?".to_owned()
        }
        TaskState::Cancelled => "Task cancelled.".to_owned(),
        _ => "Working on your request.".to_owned(),
    }
}

async fn speak_reply_best_effort(settings: &Settings, text: &str) {
    let gw_err = match GatewayTtsAdapter::new(settings.base_url.clone(), settings.api_key.clone(), None)
    {
        Ok(gw) => match gw.synthesize(text).await {
            Ok(_) => return,
            Err(err) => format_error_chain(&err),
        },
        Err(err) => format_error_chain(&err),
    };
    warn!(gateway_error = %gw_err, "Gateway TTS failed; falling back to local TTS");
    if let Err(local_err) = LocalSystemTts.synthesize(text).await {
        warn!(
            gateway_error = %gw_err,
            local_error = %format_error_chain(&local_err),
            "Voice TTS unavailable on both gateway and local backends"
        );
    }
}

/// Launch or raise the single-instance native GTK3 Ambient Overlay when a wake phrase fires.
/// Fails silently if no desktop display or Python/GTK3 runtime is available.
fn present_native_ambient_overlay() {
    let has_display = std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some();
    if !has_display {
        debug!("Ambient Overlay skipped: no WAYLAND_DISPLAY or DISPLAY set");
        return;
    }
    let candidates = [
        PathBuf::from("apps/forge-ui/native/ambient_overlay.py"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent()?.parent()?.parent().map(|r| r.join("apps/forge-ui/native/ambient_overlay.py")))
            .unwrap_or_default(),
    ];
    let Some(script) = candidates.into_iter().find(|p| p.is_file()) else {
        debug!("Ambient Overlay script not found (expected apps/forge-ui/native/ambient_overlay.py)");
        return;
    };
    match std::process::Command::new("python3")
        .arg(&script)
        .arg("--auto-hide")
        .env_remove("API_KEY")
        .env_remove("GEMINI_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
    {
        Ok(_) => info!(script = %script.display(), "Ambient Overlay launched"),
        Err(err) => warn!(script = %script.display(), error = %err, "Could not launch Ambient Overlay"),
    }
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
            crate::config::ModelProviderSelection::Local,
            "http://127.0.0.1:8080".to_owned(),
            "llama-3.2-1b".to_owned(),
            "https://generativelanguage.googleapis.com".to_owned(),
            "gemini-4-hydrogen".to_owned(),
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
                            subtasks: Vec::new(),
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

    #[test]
    fn voice_session_stop_immediately_disables_mic_even_when_busy() {
        use std::sync::atomic::Ordering;

        let state = Arc::new(ServiceState::new(
            "secret-token".to_owned(),
            crate::config::ModelProviderSelection::Local,
            "http://127.0.0.1:8080".to_owned(),
            "llama-3.2-1b".to_owned(),
            "https://generativelanguage.googleapis.com".to_owned(),
            "gemini-4-hydrogen".to_owned(),
            Arc::new(AtomicBool::new(false)),
        ));
        state.voice_busy.store(true, Ordering::SeqCst);
        state
            .voice_session
            .lock()
            .unwrap()
            .start_listening(true)
            .unwrap();

        let stop_req = || IpcRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: "req-stop".to_owned(),
            auth_token: "secret-token".to_owned(),
            kind: IpcRequestKind::VoiceSessionStop,
            payload: serde_json::json!({}),
        };

        // First stop while busy+listening immediately ends mic capture (-> transcribing)
        let first = state.handle_request(stop_req());
        assert!(first.ok);
        let first_overlay = first.data.unwrap()["overlay"].clone();
        assert_eq!(first_overlay["state"], "transcribing");
        assert_eq!(first_overlay["mic_active"], false);
        assert!(state.voice_stop_recording.load(Ordering::SeqCst));

        // Second stop while transcribing cancels immediately (-> idle)
        let second = state.handle_request(stop_req());
        assert!(second.ok);
        let second_overlay = second.data.unwrap()["overlay"].clone();
        assert_eq!(second_overlay["state"], "idle");
        assert!(state.voice_cancel_requested.load(Ordering::SeqCst));
    }

    #[test]
    fn recognizes_voice_dismiss_phrases_and_builds_spoken_replies() {
        assert!(super::is_voice_dismiss_phrase("No, thanks!"));
        assert!(super::is_voice_dismiss_phrase("  That's all. "));
        assert!(!super::is_voice_dismiss_phrase("Open Firefox"));

        let verified_rec = ServiceTaskRecord {
            task_id: "svc-1".to_owned(),
            state: TaskState::Verified,
            created_unix_seconds: 1,
            pending_approval: None,
            subtasks: Vec::new(),
            report: None,
        };
        assert!(super::build_spoken_task_reply(&verified_rec).contains("Anything else?"));
        assert_eq!(super::build_spoken_task_reply_concise(&verified_rec), "Done.");
    }

    #[test]
    fn voice_helpers_resolve_pending_approvals_and_cancel_active_tasks() {
        use crate::{
            agent::validator::RiskLevel,
            service::protocol::ApprovalAction,
        };

        let state = Arc::new(ServiceState::new(
            "secret-token".to_owned(),
            crate::config::ModelProviderSelection::Local,
            "http://127.0.0.1:8080".to_owned(),
            "llama-3.2-1b".to_owned(),
            "https://generativelanguage.googleapis.com".to_owned(),
            "gemini-4-hydrogen".to_owned(),
            Arc::new(AtomicBool::new(false)),
        ));
        let approval_slot = Arc::new(Mutex::new(None));
        let cancelled_flag = Arc::new(AtomicBool::new(false));
        state.tasks.lock().unwrap().insert(
            "svc-approval-1".to_owned(),
            ManagedTask {
                record: ServiceTaskRecord {
                    task_id: "svc-approval-1".to_owned(),
                    state: TaskState::AwaitingApproval,
                    created_unix_seconds: 100,
                    pending_approval: Some(super::PendingApproval {
                        primitive: "shell.run".to_owned(),
                        risk_level: RiskLevel::High,
                        summary: "Run git status".to_owned(),
                    }),
                    subtasks: Vec::new(),
                    report: None,
                },
                cancelled: Arc::clone(&cancelled_flag),
                approval_response: Arc::clone(&approval_slot),
            },
        );

        assert!(state.has_pending_approval());
        assert!(state.spoken_status_summary().contains("waiting for your approval"));
        let resolved = state.resolve_pending_approval_by_voice(ApprovalAction::Approve);
        assert_eq!(resolved.as_deref(), Some("svc-approval-1"));
        assert_eq!(*approval_slot.lock().unwrap(), Some(ApprovalAction::Approve));
        assert!(!state.has_pending_approval());

        let cancelled_count = state.cancel_active_tasks_by_voice();
        assert_eq!(cancelled_count, 1);
        assert!(cancelled_flag.load(std::sync::atomic::Ordering::Relaxed));
    }
}
