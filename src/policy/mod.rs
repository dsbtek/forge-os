pub mod tool_config;

use anyhow::{bail, Result};

use crate::planning::{Application, Operation, PlanResponse, PlanStatus};

pub fn validate_plan(plan: &PlanResponse) -> Result<()> {
    if plan.summary.trim().is_empty() {
        bail!("Plan summary must not be empty");
    }
    if plan.summary.len() > 1000
        || plan.steps.iter().any(|step| {
            step.description.trim().is_empty() || step.description.len() > 1000
        })
        || plan.success_criteria.iter().any(|criterion| {
            criterion.trim().is_empty() || criterion.len() > 500
        })
        || plan.clarifying_questions.iter().any(|question| {
            question.trim().is_empty() || question.len() > 500
        })
    {
        bail!("Plan contains empty or oversized text fields");
    }

    match plan.status {
        PlanStatus::Ready => {
            if plan.steps.is_empty() || plan.steps.len() > 50 {
                bail!("A ready plan must contain between 1 and 50 steps");
            }
            if plan.success_criteria.is_empty() || plan.success_criteria.len() > 20 {
                bail!("A ready plan must contain between 1 and 20 success criteria");
            }
            if !plan.clarifying_questions.is_empty() {
                bail!("A ready plan must not contain clarifying questions");
            }
            if plan
                .success_criteria
                .iter()
                .any(|criterion| is_placeholder(criterion))
            {
                bail!("Success criteria must describe concrete, observable results");
            }
        }
        PlanStatus::NeedsClarification => {
            if plan.clarifying_questions.is_empty() || plan.clarifying_questions.len() > 5 {
                bail!("A clarification response must contain between 1 and 5 questions");
            }
            if !plan.steps.is_empty() || !plan.success_criteria.is_empty() {
                bail!("A clarification response must not contain executable steps or success criteria");
            }
        }
    }

    for step in &plan.steps {
        let valid_pair = match step.operation {
            Operation::BrowserNavigate => step.application == Application::Firefox,
            Operation::DocumentCreate | Operation::DocumentEdit => {
                step.application == Application::LibreOfficeWriter
            }
            Operation::WebSearch => step.application == Application::Web,
            Operation::WorkspaceRead | Operation::WorkspaceWrite => {
                step.application == Application::Workspace
            }
            Operation::AppLaunch
            | Operation::UiObserve
            | Operation::UiActivate
            | Operation::UiTypeText => {
                matches!(
                    step.application,
                    Application::Firefox | Application::LibreOfficeWriter
                )
            }
        };
        if !valid_pair {
            bail!(
                "Operation {:?} is not supported for application {:?}",
                step.operation,
                step.application
            );
        }
    }
    Ok(())
}

pub fn missing_required_input(task: &str) -> Option<String> {
    let task_lower = task.to_lowercase();
    let navigation_requested = ["navigate", "visit", "go to"]
        .iter()
        .any(|phrase| task_lower.contains(phrase));
    if navigation_requested && !contains_http_url(task) {
        return Some("What full URL should I open in Firefox?".into());
    }
    None
}

pub fn validate_plan_for_task(task: &str, plan: &PlanResponse) -> Result<()> {
    validate_plan(plan)?;
    if plan.status != PlanStatus::Ready {
        return Ok(());
    }

    let task_lower = task.to_lowercase();
    let firefox_launch_requested = ["open firefox", "launch firefox", "start firefox"]
        .iter()
        .any(|phrase| task_lower.contains(phrase));
    if firefox_launch_requested
        && !plan.steps.iter().any(|step| {
            step.application == Application::Firefox && step.operation == Operation::AppLaunch
        })
    {
        bail!("Plan omitted the requested Firefox launch step");
    }

    let navigation_requested = ["navigate", "visit", "go to"]
        .iter()
        .any(|phrase| task_lower.contains(phrase));
    if navigation_requested
        && !plan.steps.iter().any(|step| {
            step.application == Application::Firefox
                && step.operation == Operation::BrowserNavigate
        })
    {
        bail!("Plan omitted the requested Firefox navigation step");
    }
    Ok(())
}

fn contains_http_url(task: &str) -> bool {
    task.split_whitespace().any(|word| {
        let candidate = word.trim_matches(|character: char| {
            matches!(
                character,
                '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '.'
            )
        });
        reqwest::Url::parse(candidate)
            .map(|url| {
                matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
            })
            .unwrap_or(false)
    })
}

fn is_placeholder(value: &str) -> bool {
    let normalized = value
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "observable condition"
            | "success criteria"
            | "task completed"
            | "completed successfully"
            | "desired outcome achieved"
            | "tbd"
            | "n/a"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(application: Application, operation: Operation) -> PlanResponse {
        PlanResponse {
            status: PlanStatus::Ready,
            summary: "Create a document".into(),
            steps: vec![crate::planning::PlanStep {
                application,
                operation,
                description: "Create a new document".into(),
            }],
            success_criteria: vec!["The document exists".into()],
            clarifying_questions: vec![],
        }
    }

    #[test]
    fn accepts_writer_document_operation() {
        assert!(validate_plan(&plan(
            Application::LibreOfficeWriter,
            Operation::DocumentCreate
        ))
        .is_ok());
    }

    #[test]
    fn rejects_browser_operation_for_writer() {
        assert!(validate_plan(&plan(
            Application::LibreOfficeWriter,
            Operation::BrowserNavigate
        ))
        .is_err());
    }

    #[test]
    fn rejects_empty_success_criteria() {
        let mut proposal = plan(Application::Firefox, Operation::AppLaunch);
        proposal.success_criteria.clear();
        assert!(validate_plan(&proposal).is_err());
    }

    #[test]
    fn rejects_placeholder_success_criteria() {
        let mut proposal = plan(Application::Firefox, Operation::AppLaunch);
        proposal.success_criteria = vec!["observable condition".into()];
        assert!(validate_plan(&proposal).is_err());
    }

    #[test]
    fn asks_for_missing_navigation_url() {
        let question = missing_required_input(
            "Open Firefox and navigate to the page I specify",
        );
        assert_eq!(
            question.as_deref(),
            Some("What full URL should I open in Firefox?")
        );
    }

    #[test]
    fn accepts_a_structured_clarification_without_actions() {
        let proposal = PlanResponse {
            status: PlanStatus::NeedsClarification,
            summary: "The destination is missing.".into(),
            steps: vec![],
            success_criteria: vec![],
            clarifying_questions: vec!["What full URL should I open in Firefox?".into()],
        };
        assert!(validate_plan(&proposal).is_ok());
    }

    #[test]
    fn does_not_ask_for_a_supplied_navigation_url() {
        assert!(missing_required_input("Navigate to https://example.com").is_none());
    }

    #[test]
    fn ready_plan_must_include_requested_browser_actions() {
        let incomplete = plan(Application::Firefox, Operation::UiObserve);
        assert!(validate_plan_for_task(
            "Open Firefox and navigate to https://example.com",
            &incomplete
        )
        .is_err());
    }

    #[test]
    fn ready_plan_accepts_launch_and_navigation_steps() {
        let proposal = PlanResponse {
            status: PlanStatus::Ready,
            summary: "Open the requested page in Firefox.".into(),
            steps: vec![
                crate::planning::PlanStep {
                    application: Application::Firefox,
                    operation: Operation::AppLaunch,
                    description: "Open Firefox.".into(),
                },
                crate::planning::PlanStep {
                    application: Application::Firefox,
                    operation: Operation::BrowserNavigate,
                    description: "Navigate to https://example.com.".into(),
                },
            ],
            success_criteria: vec!["Firefox displays the requested page.".into()],
            clarifying_questions: vec![],
        };
        assert!(validate_plan_for_task(
            "Open Firefox and navigate to https://example.com",
            &proposal
        )
        .is_ok());
    }

    #[test]
    fn clarification_response_cannot_include_steps() {
        let mut proposal = plan(Application::Firefox, Operation::AppLaunch);
        proposal.status = PlanStatus::NeedsClarification;
        proposal.clarifying_questions = vec!["Which page?".into()];
        assert!(validate_plan(&proposal).is_err());
    }

    #[test]
    fn rejects_unknown_model_operations() {
        let response = r#"{
            "status": "ready",
            "summary": "Run a command",
            "steps": [{
                "application": "firefox",
                "operation": "shell.execute",
                "description": "Run a shell command"
            }],
            "success_criteria": ["Command completed"],
            "clarifying_questions": []
        }"#;
        assert!(serde_json::from_str::<PlanResponse>(response).is_err());
    }

    #[test]
    fn accepts_web_search_and_workspace_operations_only_with_matching_scope() {
        assert!(validate_plan(&plan(Application::Web, Operation::WebSearch)).is_ok());
        assert!(validate_plan(&plan(Application::Workspace, Operation::WorkspaceRead)).is_ok());
        assert!(validate_plan(&plan(Application::Workspace, Operation::WorkspaceWrite)).is_ok());
        assert!(validate_plan(&plan(Application::Firefox, Operation::WorkspaceWrite)).is_err());
        assert!(validate_plan(&plan(Application::Workspace, Operation::WebSearch)).is_err());
    }
}
