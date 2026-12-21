use anyhow::{bail, Result};

use crate::planning::{Application, Operation, PlanResponse};

pub fn validate_plan(plan: &PlanResponse) -> Result<()> {
    if plan.summary.trim().is_empty() {
        bail!("Plan summary must not be empty");
    }
    if plan.steps.is_empty() || plan.steps.len() > 50 {
        bail!("Plan must contain between 1 and 50 steps");
    }
    if plan.success_criteria.is_empty() || plan.success_criteria.len() > 20 {
        bail!("Plan must contain between 1 and 20 success criteria");
    }
    if plan.summary.len() > 1000
        || plan.steps.iter().any(|step| {
            step.description.trim().is_empty() || step.description.len() > 1000
        })
        || plan.success_criteria.iter().any(|criterion| {
            criterion.trim().is_empty() || criterion.len() > 500
        })
    {
        bail!("Plan contains empty or oversized text fields");
    }

    for step in &plan.steps {
        let valid_pair = match step.operation {
            Operation::BrowserNavigate => step.application == Application::Firefox,
            Operation::DocumentCreate | Operation::DocumentEdit => {
                step.application == Application::LibreOfficeWriter
            }
            Operation::AppLaunch
            | Operation::UiObserve
            | Operation::UiActivate
            | Operation::UiTypeText => true,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(application: Application, operation: Operation) -> PlanResponse {
        PlanResponse {
            summary: "Create a document".into(),
            steps: vec![crate::planning::PlanStep {
                application,
                operation,
                description: "Create a new document".into(),
            }],
            success_criteria: vec!["The document exists".into()],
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
    fn rejects_unknown_model_operations() {
        let response = r#"{
            "summary": "Run a command",
            "steps": [{
                "application": "firefox",
                "operation": "shell.execute",
                "description": "Run a shell command"
            }],
            "success_criteria": ["Command completed"]
        }"#;
        assert!(serde_json::from_str::<PlanResponse>(response).is_err());
    }
}
