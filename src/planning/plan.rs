use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Application {
    Firefox,
    #[serde(rename = "libreoffice-writer")]
    LibreOfficeWriter,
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
    pub steps: Vec<PlanStep>,
    pub success_criteria: Vec<String>,
    pub clarifying_questions: Vec<String>,
    pub requires_user_approval: bool,
}

impl From<PlanResponse> for Plan {
    fn from(response: PlanResponse) -> Self {
        let requires_user_approval =
            response.status == PlanStatus::Ready && !response.steps.is_empty();
        Self {
            status: response.status,
            summary: response.summary,
            steps: response.steps,
            success_criteria: response.success_criteria,
            clarifying_questions: response.clarifying_questions,
            requires_user_approval,
        }
    }
}

impl Plan {
    pub fn needs_clarification(question: String) -> Self {
        Self {
            status: PlanStatus::NeedsClarification,
            summary: "More information is needed before planning.".into(),
            steps: Vec::new(),
            success_criteria: Vec::new(),
            clarifying_questions: vec![question],
            requires_user_approval: false,
        }
    }
}
