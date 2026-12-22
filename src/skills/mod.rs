mod catalog;
pub mod manifest;
pub mod registry;
pub mod retriever;
mod teaching;

pub use catalog::catalog;
pub use manifest::{validate_manifest_file, validate_navigation_skill_file};
pub use registry::{
    activate_skill_version, install_skill, list_installed_skills, load_active_skill_documents,
    resolve_installed_skill, rollback_skill_version,
};
pub use retriever::{retrieve_skills, RetrievedSkill};
pub use teaching::{
    delete_teaching_draft, list_teaching_drafts, new_teaching_draft, read_teaching_draft,
    save_teaching_draft, validate_draft_name, TeachingDraft,
};
