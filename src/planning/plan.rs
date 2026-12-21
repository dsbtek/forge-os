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
    pub summary: String,
    pub steps: Vec<PlanStep>,
    pub success_criteria: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Plan {
    pub summary: String,
    pub steps: Vec<PlanStep>,
    pub success_criteria: Vec<String>,
    pub requires_user_approval: bool,
}

impl From<PlanResponse> for Plan {
    fn from(response: PlanResponse) -> Self {
        Self {
            summary: response.summary,
            steps: response.steps,
            success_criteria: response.success_criteria,
            requires_user_approval: true,
        }
    }
}
