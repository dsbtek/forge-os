use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::Result;
use tokio::sync::Semaphore;
use tracing::{error, info, info_span, Instrument};

use crate::{
    model::provider::{BoxFuture, ModelProvider},
    observability::format_error_chain,
    skills::v2::SkillV2Body,
};

use super::{
    loop_engine::{run_agent_loop_with_role, ToolExecutor, ToolPolicyGate, UserClarifier},
    queue::{synthetic_subtask_report, SubTaskResult, TaskEnvelope, TaskQueue},
    state::{LoopBudget, TaskState},
    verifier::TaskVerifier,
};

pub struct SubAgentRuntime {
    pub provider: Box<dyn ModelProvider>,
    pub policy_gate: Box<dyn ToolPolicyGate>,
    pub executor: Box<dyn ToolExecutor>,
    pub verifier: Box<dyn TaskVerifier>,
    pub clarifier: Box<dyn UserClarifier>,
    pub selected_skills: Vec<String>,
    pub loaded_skill_bodies: Vec<SkillV2Body>,
}

/// Factory implemented by CLI and Service runtimes to construct isolated per-subtask
/// providers, policy gates, executors, and skill sets for Sub-Agent workers.
pub trait SubAgentRuntimeFactory: Send + Sync {
    fn build_runtime<'a>(
        &'a self,
        envelope: &'a TaskEnvelope,
        cancelled: Arc<AtomicBool>,
    ) -> BoxFuture<'a, Result<SubAgentRuntime>>;
}

/// Spawn a bounded async worker pool that drains ready `TaskEnvelope`s from `queue`
/// and publishes `SubTaskResult`s back until `done` or `cancelled` is signaled.
pub fn spawn_worker_pool(
    queue: Arc<dyn TaskQueue>,
    factory: Arc<dyn SubAgentRuntimeFactory>,
    max_concurrency: usize,
    cancelled: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    let concurrency = max_concurrency.clamp(1, 4);
    tokio::spawn(async move {
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let work_notify = queue.work_notify();
        let mut active_workers = tokio::task::JoinSet::new();

        while !done.load(Ordering::Relaxed) && !cancelled.load(Ordering::Relaxed) {
            // Reap any finished worker handles to avoid unbounded JoinSet growth.
            while active_workers.try_join_next().is_some() {}

            let permit = match Arc::clone(&semaphore).try_acquire_owned() {
                Ok(p) => p,
                Err(_) => {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(50),
                        work_notify.notified(),
                    )
                    .await;
                    continue;
                }
            };

            let Some(envelope) = queue.claim_next_ready() else {
                drop(permit);
                let _ = tokio::time::timeout(
                    Duration::from_millis(100),
                    work_notify.notified(),
                )
                .await;
                continue;
            };

            let queue_ref = Arc::clone(&queue);
            let factory_ref = Arc::clone(&factory);
            let cancel_ref = Arc::clone(&cancelled);
            let worker_span = info_span!(
                "subagent.worker",
                parent_task_id = %envelope.parent_task_id,
                subtask_id = %envelope.subtask_id,
                role = envelope.role.as_str(),
            );

            active_workers.spawn(
                async move {
                    let _permit = permit;
                    info!(
                        max_steps = envelope.max_steps,
                        max_seconds = envelope.max_seconds,
                        "Sub-agent worker started subtask"
                    );
                    let report = match factory_ref
                        .build_runtime(&envelope, Arc::clone(&cancel_ref))
                        .await
                    {
                        Ok(mut rt) => {
                            let budget = LoopBudget {
                                max_steps: envelope.max_steps.max(1),
                                max_wall_clock: Duration::from_secs(envelope.max_seconds.max(5)),
                                max_total_tokens: envelope.max_tokens.max(512),
                                max_invalid_tool_calls: 3,
                                max_replans: 1,
                                max_consecutive_errors: 2,
                            };
                            match run_agent_loop_with_role(
                                envelope.subtask_id.clone(),
                                &envelope.instruction,
                                rt.selected_skills,
                                &rt.loaded_skill_bodies,
                                rt.provider.as_ref(),
                                rt.policy_gate.as_mut(),
                                rt.executor.as_mut(),
                                rt.verifier.as_ref(),
                                rt.clarifier.as_mut(),
                                budget,
                                cancel_ref,
                                Some(envelope.role),
                            )
                            .await
                            {
                                Ok(rep) => rep,
                                Err(err) => {
                                    error!(
                                        error = %err,
                                        error_chain = %format_error_chain(&err),
                                        "Sub-agent execution returned unhandled error"
                                    );
                                    synthetic_subtask_report(
                                        &envelope.subtask_id,
                                        TaskState::Failed,
                                        format!("Sub-agent execution failed: {err}"),
                                        Some(err.to_string()),
                                    )
                                }
                            }
                        }
                        Err(err) => {
                            error!(
                                error = %err,
                                error_chain = %format_error_chain(&err),
                                "Sub-agent failed to initialize runtime"
                            );
                            synthetic_subtask_report(
                                &envelope.subtask_id,
                                TaskState::Failed,
                                format!("Sub-agent initialization failed: {err}"),
                                Some(err.to_string()),
                            )
                        }
                    };

                    info!(
                        final_state = ?report.final_state,
                        steps = report.steps_executed,
                        tokens = report.tokens_used,
                        elapsed_ms = report.elapsed_ms,
                        "Sub-agent worker finished subtask"
                    );
                    let _ = queue_ref.publish_result(SubTaskResult {
                        subtask_id: envelope.subtask_id,
                        parent_task_id: envelope.parent_task_id,
                        role: envelope.role,
                        report,
                    });
                }
                .instrument(worker_span),
            );
        }

        while active_workers.join_next().await.is_some() {}
    })
}
