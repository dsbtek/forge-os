mod catalog;
mod manifest;
mod registry;
mod teaching;

pub use catalog::catalog;
pub use manifest::{validate_manifest_file, validate_navigation_skill_file};
pub use registry::{
    install_navigation_skill, list_installed_skills, resolve_installed_skill,
    resolve_navigation_skill_for_task,
};
pub use teaching::{new_teaching_draft, save_teaching_draft, validate_draft_name, TeachingDraft};
