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
            description:
                "Activate a uniquely named visible enabled button through its accessibility click action",
            implemented: true,
        },
        SkillInfo {
            operation: Operation::UiTypeText,
            description:
                "Enter reviewed text into one uniquely named, empty, single-line accessible field",
            implemented: true,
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
        SkillInfo {
            operation: Operation::WebSearch,
            description: "Propose a read-only web search for public information",
            implemented: false,
        },
        SkillInfo {
            operation: Operation::WorkspaceRead,
            description:
                "Read a bounded UTF-8 text file in the active workspace after confirmation",
            implemented: true,
        },
        SkillInfo {
            operation: Operation::WorkspaceWrite,
            description:
                "Create a bounded UTF-8 file in the workspace root; never overwrite existing files",
            implemented: true,
        },
    ]
}
