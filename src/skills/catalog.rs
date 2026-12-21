use serde::Serialize;

use crate::planning::Operation;

#[derive(Serialize)]
pub struct SkillInfo {
    pub operation: Operation,
    pub description: &'static str,
    pub implemented: bool,
}

pub fn catalog() -> Vec<SkillInfo> {
    vec![
        SkillInfo {
            operation: Operation::AppLaunch,
            description: "Launch an allow-listed desktop application after confirmation",
            implemented: true,
        },
        SkillInfo {
            operation: Operation::UiObserve,
            description: "Observe a bounded accessibility tree after consent",
            implemented: true,
        },
        SkillInfo {
            operation: Operation::UiActivate,
            description: "Propose activating a specifically identified UI control",
            implemented: false,
        },
        SkillInfo {
            operation: Operation::UiTypeText,
            description: "Propose entering task-provided or reviewed text",
            implemented: false,
        },
        SkillInfo {
            operation: Operation::BrowserNavigate,
            description: "Navigate Firefox to a user-provided URL after confirmation",
            implemented: true,
        },
        SkillInfo {
            operation: Operation::DocumentCreate,
            description: "Propose creating a document at a user-approved location",
            implemented: false,
        },
        SkillInfo {
            operation: Operation::DocumentEdit,
            description: "Propose editing a user-selected Writer document",
            implemented: false,
        },
    ]
}
