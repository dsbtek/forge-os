use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStage {
    Accept,
    RetrieveSkills,
    Plan,
    Authorize,
    Execute,
    Verify,
    Report,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Ok,
    Skipped,
    Denied,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TraceEvent {
    pub timestamp_unix_seconds: u64,
    pub stage: LifecycleStage,
    pub status: StageStatus,
    pub message: String,
}

/// Sanitized, user-visible execution trace for a single CLI task.
/// Callers must never pass raw task prompts, URLs, credentials, or observed UI text.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ExecutionTrace {
    pub events: Vec<TraceEvent>,
}

impl ExecutionTrace {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, stage: LifecycleStage, status: StageStatus, message: impl Into<String>) {
        let timestamp_unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.events.push(TraceEvent {
            timestamp_unix_seconds,
            stage,
            status,
            message: message.into(),
        });
    }

    pub fn print_summary(&self) {
        eprintln!("Execution trace:");
        for event in &self.events {
            eprintln!(
                "  [{:?}/{:?}] {}",
                event.stage, event.status, event.message
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ExecutionTrace, LifecycleStage, StageStatus};

    #[test]
    fn records_ordered_lifecycle_events() {
        let mut trace = ExecutionTrace::new();
        trace.record(LifecycleStage::Accept, StageStatus::Ok, "Accepted task");
        trace.record(
            LifecycleStage::Authorize,
            StageStatus::Denied,
            "User declined action",
        );
        assert_eq!(trace.events.len(), 2);
        assert_eq!(trace.events[0].stage, LifecycleStage::Accept);
        assert_eq!(trace.events[1].stage, LifecycleStage::Authorize);
        assert_eq!(trace.events[1].status, StageStatus::Denied);
    }
}
