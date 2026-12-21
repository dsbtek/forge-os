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
            description: "Propose launching an allow-listed desktop application",
            implemented: false,
        },
        SkillInfo {
            operation: Operation::UiObserve,
            description: "Propose observing the task-approved foreground application",
            implemented: false,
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
            description: "Propose navigating Firefox to an approved URL",
            implemented: false,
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
