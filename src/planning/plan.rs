use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Application {
    Firefox,
    #[serde(rename = "libreoffice-writer")]
    LibreOfficeWriter,
    Workspace,
    Web,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Operation {
    #[serde(rename = "app.launch")]
    AppLaunch,
    #[serde(rename = "ui.observe")]
    UiObserve,
    #[serde(rename = "ui.activate")]
    UiActivate,
    #[serde(rename = "ui.type_text")]
    UiTypeText,
    #[serde(rename = "browser.navigate")]
    BrowserNavigate,
    #[serde(rename = "document.create")]
    DocumentCreate,
    #[serde(rename = "document.edit")]
    DocumentEdit,
    #[serde(rename = "web.search")]
    WebSearch,
    #[serde(rename = "workspace.read")]
    WorkspaceRead,
    #[serde(rename = "workspace.write")]
    WorkspaceWrite,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Ready,
    NeedsClarification,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStep {
    pub application: Application,
    pub operation: Operation,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanResponse {
    pub status: PlanStatus,
    pub summary: String,
    pub steps: Vec<PlanStep>,
    pub success_criteria: Vec<String>,
    pub clarifying_questions: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Plan {
    pub status: PlanStatus,
    pub summary: String,
    pub matched_skills: Vec<String>,
    pub steps: Vec<PlanStep>,
    pub success_criteria: Vec<String>,
    pub clarifying_questions: Vec<String>,
    pub requires_user_approval: bool,
}

impl Plan {
    pub fn from_response(response: PlanResponse, matched_skills: Vec<String>) -> Self {
        let requires_user_approval =
            response.status == PlanStatus::Ready && !response.steps.is_empty();
        Self {
            status: response.status,
            summary: response.summary,
            matched_skills,
            steps: response.steps,
            success_criteria: response.success_criteria,
            clarifying_questions: response.clarifying_questions,
            requires_user_approval,
        }
    }

    pub fn needs_clarification(question: String) -> Self {
        Self {
            status: PlanStatus::NeedsClarification,
            summary: "More information is needed before planning.".into(),
            matched_skills: Vec::new(),
            steps: Vec::new(),
            success_criteria: Vec::new(),
            clarifying_questions: vec![question],
            requires_user_approval: false,
        }
    }
}
