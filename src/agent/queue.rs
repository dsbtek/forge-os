use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

use super::state::{AgentReport, SubAgentRole, SubTaskLiveStatus, SubTaskStatus, TaskState};

const MAX_QUEUE_JOURNAL_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug)]
pub struct TaskEnvelope {
    pub subtask_id: String,
    pub parent_task_id: String,
    pub role: SubAgentRole,
    pub instruction: String,
    pub depends_on: Vec<String>,
    pub max_steps: usize,
    pub max_seconds: u64,
    pub max_tokens: u64,
}

#[derive(Clone, Debug)]
pub struct SubTaskResult {
    pub subtask_id: String,
    pub parent_task_id: String,
    pub role: SubAgentRole,
    pub report: AgentReport,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct QueueSnapshot {
    pub queued: usize,
    pub running: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub items: Vec<SubTaskLiveStatus>,
}

/// Pluggable message queue abstraction decoupling the Supervisor from Sub-Agent workers.
/// Allows swapping in an external broker (e.g., Redis Streams or NATS) without changing
/// Supervisor or Sub-Agent execution logic.
pub trait TaskQueue: Send + Sync {
    fn enqueue(&self, envelope: TaskEnvelope) -> Result<()>;
    fn claim_next_ready(&self) -> Option<TaskEnvelope>;
    fn publish_result(&self, result: SubTaskResult) -> Result<()>;
    fn cancel_parent(&self, parent_task_id: &str);
    fn snapshot(&self, parent_task_id: Option<&str>) -> QueueSnapshot;
    fn results_for_ids(&self, expected_ids: &[String]) -> Vec<SubTaskResult>;
    fn work_notify(&self) -> Arc<Notify>;
    fn result_notify(&self) -> Arc<Notify>;
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum QueueJournalEventKind {
    Enqueued,
    Claimed,
    Completed,
    Failed,
    Cancelled,
}

/// Sanitized durable journal record (never stores raw instructions, prompts, or secrets).
#[derive(Serialize)]
struct QueueJournalEvent<'a> {
    timestamp_unix_seconds: u64,
    parent_task_id: &'a str,
    subtask_id: &'a str,
    role: SubAgentRole,
    event: QueueJournalEventKind,
}

struct QueueEntry {
    envelope: TaskEnvelope,
    status: SubTaskStatus,
    result: Option<SubTaskResult>,
}

#[derive(Default)]
struct QueueInner {
    order: VecDeque<String>,
    entries: BTreeMap<String, QueueEntry>,
    completed_ids: HashMap<String, SubTaskStatus>,
}

/// Local-first in-process async Tokio message queue with DAG dependency gating
/// and optional private (`0600`) JSONL lifecycle journaling.
pub struct LocalDurableQueue {
    inner: Mutex<QueueInner>,
    work_notify: Arc<Notify>,
    result_notify: Arc<Notify>,
    journal_path: Option<PathBuf>,
}

impl LocalDurableQueue {
    pub fn new_default() -> Self {
        let journal_path = data_home_directory()
            .ok()
            .map(|d| d.join("forgeos").join("queue").join("events.jsonl"));
        Self::with_journal_path(journal_path)
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self::with_journal_path(None)
    }

    pub fn with_journal_path(journal_path: Option<PathBuf>) -> Self {
        Self {
            inner: Mutex::new(QueueInner::default()),
            work_notify: Arc::new(Notify::new()),
            result_notify: Arc::new(Notify::new()),
            journal_path,
        }
    }

    fn append_journal(
        &self,
        parent_task_id: &str,
        subtask_id: &str,
        role: SubAgentRole,
        event: QueueJournalEventKind,
    ) {
        let Some(path) = &self.journal_path else {
            return;
        };
        let record = QueueJournalEvent {
            timestamp_unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            parent_task_id,
            subtask_id,
            role,
            event,
        };
        if let Err(err) = append_queue_journal_at(path, &record) {
            warn!(
                path = %path.display(),
                error = %err,
                "Could not append queue lifecycle event to journal"
            );
        }
    }
}

impl TaskQueue for LocalDurableQueue {
    fn enqueue(&self, envelope: TaskEnvelope) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if inner.entries.contains_key(&envelope.subtask_id) {
            bail!("Duplicate subtask_id '{}' in task queue", envelope.subtask_id);
        }
        let parent_id = envelope.parent_task_id.clone();
        let sub_id = envelope.subtask_id.clone();
        let role = envelope.role;

        inner.order.push_back(sub_id.clone());
        inner.entries.insert(
            sub_id.clone(),
            QueueEntry {
                envelope,
                status: SubTaskStatus::Queued,
                result: None,
            },
        );
        drop(inner);

        info!(
            parent_task_id = %parent_id,
            subtask_id = %sub_id,
            role = role.as_str(),
            "Enqueued subtask on message queue"
        );
        self.append_journal(&parent_id, &sub_id, role, QueueJournalEventKind::Enqueued);
        self.work_notify.notify_waiters();
        Ok(())
    }

    fn claim_next_ready(&self) -> Option<TaskEnvelope> {
        let mut inner = self.inner.lock().unwrap();
        let mut claimed: Option<TaskEnvelope> = None;
        let mut failed_cascade: Vec<(String, String, SubAgentRole, String)> = Vec::new();

        // Check queued entries in FIFO order; cascade-fail any whose dependency already failed/cancelled.
        let queued_ids: Vec<String> = inner.order.iter().cloned().collect();
        for id in queued_ids {
            let Some(entry) = inner.entries.get(&id) else {
                continue;
            };
            if entry.status != SubTaskStatus::Queued {
                continue;
            }
            let mut dep_failed: Option<String> = None;
            let mut all_deps_ok = true;
            for dep in &entry.envelope.depends_on {
                match inner.completed_ids.get(dep) {
                    Some(SubTaskStatus::Verified | SubTaskStatus::Partial) => {}
                    Some(SubTaskStatus::Failed | SubTaskStatus::Cancelled) => {
                        dep_failed = Some(dep.clone());
                        all_deps_ok = false;
                        break;
                    }
                    _ => {
                        all_deps_ok = false;
                    }
                }
            }

            if let Some(failed_dep) = dep_failed {
                failed_cascade.push((
                    entry.envelope.parent_task_id.clone(),
                    id.clone(),
                    entry.envelope.role,
                    failed_dep,
                ));
                continue;
            }

            if all_deps_ok {
                let entry_mut = inner.entries.get_mut(&id).unwrap();
                entry_mut.status = SubTaskStatus::Running;
                claimed = Some(entry_mut.envelope.clone());
                break;
            }
        }

        for (parent_id, sub_id, role, failed_dep) in &failed_cascade {
            if let Some(entry_mut) = inner.entries.get_mut(sub_id) {
                let reason = format!("Skipped because prerequisite subtask '{failed_dep}' failed");
                entry_mut.status = SubTaskStatus::Failed;
                entry_mut.result = Some(SubTaskResult {
                    subtask_id: sub_id.clone(),
                    parent_task_id: parent_id.clone(),
                    role: *role,
                    report: synthetic_subtask_report(
                        sub_id,
                        TaskState::Failed,
                        reason.clone(),
                        Some(reason),
                    ),
                });
                inner
                    .completed_ids
                    .insert(sub_id.clone(), SubTaskStatus::Failed);
            }
        }
        drop(inner);

        for (parent_id, sub_id, role, _) in &failed_cascade {
            self.append_journal(parent_id, sub_id, *role, QueueJournalEventKind::Failed);
        }
        if !failed_cascade.is_empty() {
            self.result_notify.notify_waiters();
            self.work_notify.notify_waiters();
        }

        if let Some(ref env) = claimed {
            debug!(
                parent_task_id = %env.parent_task_id,
                subtask_id = %env.subtask_id,
                role = env.role.as_str(),
                "Worker claimed ready subtask"
            );
            self.append_journal(
                &env.parent_task_id,
                &env.subtask_id,
                env.role,
                QueueJournalEventKind::Claimed,
            );
        }
        claimed
    }

    fn publish_result(&self, result: SubTaskResult) -> Result<()> {
        let status = SubTaskStatus::from_task_state(result.report.final_state);
        let parent_id = result.parent_task_id.clone();
        let sub_id = result.subtask_id.clone();
        let role = result.role;

        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(entry) = inner.entries.get_mut(&sub_id) {
                entry.status = status;
                entry.result = Some(result);
            }
            inner.completed_ids.insert(sub_id.clone(), status);
        }

        let journal_kind = match status {
            SubTaskStatus::Verified | SubTaskStatus::Partial => QueueJournalEventKind::Completed,
            SubTaskStatus::Cancelled => QueueJournalEventKind::Cancelled,
            _ => QueueJournalEventKind::Failed,
        };
        info!(
            parent_task_id = %parent_id,
            subtask_id = %sub_id,
            role = role.as_str(),
            status = ?status,
            "Published subtask result to message queue"
        );
        self.append_journal(&parent_id, &sub_id, role, journal_kind);
        // Wake both workers (dependent tasks may now be unblocked) and the Supervisor.
        self.work_notify.notify_waiters();
        self.result_notify.notify_waiters();
        Ok(())
    }

    fn cancel_parent(&self, parent_task_id: &str) {
        let mut cancelled_items: Vec<(String, SubAgentRole)> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap();
            let ids: Vec<String> = inner
                .entries
                .iter()
                .filter(|(_, e)| {
                    e.envelope.parent_task_id == parent_task_id
                        && matches!(e.status, SubTaskStatus::Queued)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some(entry) = inner.entries.get_mut(&id) {
                    entry.status = SubTaskStatus::Cancelled;
                    entry.result = Some(SubTaskResult {
                        subtask_id: id.clone(),
                        parent_task_id: parent_task_id.to_owned(),
                        role: entry.envelope.role,
                        report: synthetic_subtask_report(
                            &id,
                            TaskState::Cancelled,
                            "Cancelled before execution.".to_owned(),
                            Some("cancelled".to_owned()),
                        ),
                    });
                    cancelled_items.push((id.clone(), entry.envelope.role));
                    inner.completed_ids.insert(id, SubTaskStatus::Cancelled);
                }
            }
        }
        for (sub_id, role) in cancelled_items {
            self.append_journal(
                parent_task_id,
                &sub_id,
                role,
                QueueJournalEventKind::Cancelled,
            );
        }
        self.work_notify.notify_waiters();
        self.result_notify.notify_waiters();
    }

    fn snapshot(&self, parent_task_id: Option<&str>) -> QueueSnapshot {
        let inner = self.inner.lock().unwrap();
        let mut snap = QueueSnapshot::default();
        for id in &inner.order {
            let Some(entry) = inner.entries.get(id) else {
                continue;
            };
            if let Some(pid) = parent_task_id {
                if entry.envelope.parent_task_id != pid {
                    continue;
                }
            }
            match entry.status {
                SubTaskStatus::Queued => snap.queued += 1,
                SubTaskStatus::Running | SubTaskStatus::AwaitingApproval => snap.running += 1,
                SubTaskStatus::Verified | SubTaskStatus::Partial => snap.completed += 1,
                SubTaskStatus::Failed => snap.failed += 1,
                SubTaskStatus::Cancelled => snap.cancelled += 1,
            }
            snap.items.push(SubTaskLiveStatus {
                subtask_id: entry.envelope.subtask_id.clone(),
                role: entry.envelope.role,
                status: entry.status,
                depends_on: entry.envelope.depends_on.clone(),
                summary: entry.result.as_ref().map(|r| r.report.summary.clone()),
                steps_executed: entry
                    .result
                    .as_ref()
                    .map(|r| r.report.steps_executed)
                    .unwrap_or(0),
                elapsed_ms: entry
                    .result
                    .as_ref()
                    .map(|r| r.report.elapsed_ms)
                    .unwrap_or(0),
            });
        }
        snap
    }

    fn results_for_ids(&self, expected_ids: &[String]) -> Vec<SubTaskResult> {
        let inner = self.inner.lock().unwrap();
        expected_ids
            .iter()
            .filter_map(|id| inner.entries.get(id).and_then(|e| e.result.clone()))
            .collect()
    }

    fn work_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.work_notify)
    }

    fn result_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.result_notify)
    }
}

/// Wait asynchronously until all `expected_ids` have terminal results or `cancelled` fires.
pub async fn wait_for_subtask_results(
    queue: &dyn TaskQueue,
    parent_task_id: &str,
    expected_ids: &[String],
    cancelled: &AtomicBool,
    on_progress: &mut (dyn FnMut(Vec<SubTaskLiveStatus>) + Send),
) -> Vec<SubTaskResult> {
    let notify = queue.result_notify();
    loop {
        let snap = queue.snapshot(Some(parent_task_id));
        on_progress(snap.items);

        let results = queue.results_for_ids(expected_ids);
        if results.len() >= expected_ids.len() {
            return results;
        }
        if cancelled.load(Ordering::Relaxed) {
            queue.cancel_parent(parent_task_id);
            let final_snap = queue.snapshot(Some(parent_task_id));
            on_progress(final_snap.items);
            return queue.results_for_ids(expected_ids);
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), notify.notified()).await;
    }
}

pub fn synthetic_subtask_report(
    subtask_id: &str,
    final_state: TaskState,
    summary: String,
    reason: Option<String>,
) -> AgentReport {
    AgentReport {
        task_id: subtask_id.to_owned(),
        provider_id: "queue".to_owned(),
        final_state,
        state_history: vec![final_state],
        summary,
        reason,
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
    }
}

fn append_queue_journal_at(path: &Path, record: &QueueJournalEvent<'_>) -> Result<()> {
    let dir = path
        .parent()
        .context("Queue journal path has no parent directory")?;
    ensure_private_directory(dir, "queue journal")?;

    let mut payload = Vec::new();
    serde_json::to_writer(&mut payload, record).context("Could not serialize queue event")?;
    payload.push(b'\n');

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                bail!("Queue journal path must be a regular file, not a symlink or directory");
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    bail!("Queue journal file has permissions broader than 0600");
                }
            }
            if meta.len().saturating_add(payload.len() as u64) > MAX_QUEUE_JOURNAL_BYTES {
                fs::remove_file(path).context("Could not rotate oversized queue journal")?;
                let mut file = create_private_file(path)?;
                file.write_all(&payload)?;
                return Ok(());
            }
            let mut file = OpenOptions::new().append(true).open(path)?;
            file.write_all(&payload)?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut file = create_private_file(path)?;
            file.write_all(&payload)?;
        }
        Err(err) => return Err(err.into()),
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
        synthetic_subtask_report, LocalDurableQueue, SubTaskResult, TaskEnvelope, TaskQueue,
    };
    use crate::agent::state::{SubAgentRole, SubTaskStatus, TaskState};

    fn test_journal_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-queue-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("queue").join("events.jsonl")
    }

    fn make_envelope(id: &str, role: SubAgentRole, deps: Vec<&str>) -> TaskEnvelope {
        TaskEnvelope {
            subtask_id: id.to_owned(),
            parent_task_id: "parent-1".to_owned(),
            role,
            instruction: format!("Do {id}"),
            depends_on: deps.into_iter().map(str::to_owned).collect(),
            max_steps: 4,
            max_seconds: 30,
            max_tokens: 4000,
        }
    }

    #[test]
    fn respects_dag_dependencies_and_persists_private_journal() {
        let path = test_journal_path();
        let queue = LocalDurableQueue::with_journal_path(Some(path.clone()));

        queue
            .enqueue(make_envelope("sub-1", SubAgentRole::Research, vec![]))
            .unwrap();
        queue
            .enqueue(make_envelope(
                "sub-2",
                SubAgentRole::Workspace,
                vec!["sub-1"],
            ))
            .unwrap();

        // Only sub-1 is claimable first.
        let first = queue.claim_next_ready().unwrap();
        assert_eq!(first.subtask_id, "sub-1");
        assert!(queue.claim_next_ready().is_none());

        // Publishing Verified result for sub-1 unblocks sub-2.
        queue
            .publish_result(SubTaskResult {
                subtask_id: "sub-1".to_owned(),
                parent_task_id: "parent-1".to_owned(),
                role: SubAgentRole::Research,
                report: synthetic_subtask_report("sub-1", TaskState::Verified, "Done".into(), None),
            })
            .unwrap();

        let second = queue.claim_next_ready().unwrap();
        assert_eq!(second.subtask_id, "sub-2");

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"subtask_id\":\"sub-1\""));
        assert!(raw.contains("\"event\":\"enqueued\""));
        assert!(raw.contains("\"event\":\"completed\""));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn cascade_fails_dependent_subtask_when_prerequisite_fails() {
        let queue = LocalDurableQueue::in_memory();
        queue
            .enqueue(make_envelope("sub-a", SubAgentRole::Research, vec![]))
            .unwrap();
        queue
            .enqueue(make_envelope(
                "sub-b",
                SubAgentRole::Workspace,
                vec!["sub-a"],
            ))
            .unwrap();

        let _ = queue.claim_next_ready().unwrap();
        queue
            .publish_result(SubTaskResult {
                subtask_id: "sub-a".to_owned(),
                parent_task_id: "parent-1".to_owned(),
                role: SubAgentRole::Research,
                report: synthetic_subtask_report(
                    "sub-a",
                    TaskState::Failed,
                    "Failed".into(),
                    Some("boom".into()),
                ),
            })
            .unwrap();

        // Attempting to claim triggers cascade failure of sub-b.
        assert!(queue.claim_next_ready().is_none());
        let snap = queue.snapshot(Some("parent-1"));
        assert_eq!(snap.failed, 2);
        assert_eq!(snap.items[1].status, SubTaskStatus::Failed);
    }
}
