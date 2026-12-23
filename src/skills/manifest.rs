use std::{collections::HashSet, fs, path::Path};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub(crate) const MAX_WORKSPACE_WRITE_BYTES: usize = 64 * 1024;
const MAX_STEPS: usize = 50;
const MAX_VERIFICATIONS: usize = 20;
const MAX_TAGS: usize = 20;
const MAX_GUIDANCE_CHARS: usize = 4000;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillManifest {
    pub format_version: u32,
    pub id: String,
    pub version: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub guidance: Option<String>,
    pub platforms: Vec<String>,
    #[serde(default)]
    pub applications: Vec<String>,
    pub preconditions: Vec<String>,
    pub capabilities: Vec<SkillCapability>,
    pub steps: Vec<SkillStep>,
    pub verification: Vec<SkillVerification>,
    pub limitations: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillStep {
    pub id: String,
    pub operation: SkillOperation,
    pub parameters: Map<String, Value>,
    pub max_retries: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillVerification {
    pub id: String,
    pub condition: VerificationCondition,
    pub parameters: Map<String, Value>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SkillOperation {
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
    #[serde(rename = "task.verify")]
    TaskVerify,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SkillCapability {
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
pub enum VerificationCondition {
    #[serde(rename = "window_title_matches")]
    WindowTitleMatches,
    #[serde(rename = "url_origin_matches")]
    UrlOriginMatches,
    #[serde(rename = "url_exact_matches")]
    UrlExactMatches,
    #[serde(rename = "file_exists")]
    FileExists,
    #[serde(rename = "document_text_contains")]
    DocumentTextContains,
}

impl SkillOperation {
    fn required_capability(self) -> SkillCapability {
        match self {
            Self::AppLaunch => SkillCapability::AppLaunch,
            Self::UiObserve | Self::TaskVerify => SkillCapability::UiObserve,
            Self::UiActivate => SkillCapability::UiActivate,
            Self::UiTypeText => SkillCapability::UiTypeText,
            Self::BrowserNavigate => SkillCapability::BrowserNavigate,
            Self::DocumentCreate => SkillCapability::DocumentCreate,
            Self::DocumentEdit => SkillCapability::DocumentEdit,
            Self::WebSearch => SkillCapability::WebSearch,
            Self::WorkspaceRead => SkillCapability::WorkspaceRead,
            Self::WorkspaceWrite => SkillCapability::WorkspaceWrite,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppLaunch => "app.launch",
            Self::UiObserve => "ui.observe",
            Self::UiActivate => "ui.activate",
            Self::UiTypeText => "ui.type_text",
            Self::BrowserNavigate => "browser.navigate",
            Self::DocumentCreate => "document.create",
            Self::DocumentEdit => "document.edit",
            Self::WebSearch => "web.search",
            Self::WorkspaceRead => "workspace.read",
            Self::WorkspaceWrite => "workspace.write",
            Self::TaskVerify => "task.verify",
        }
    }
}

impl SkillCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppLaunch => "app.launch",
            Self::UiObserve => "ui.observe",
            Self::UiActivate => "ui.activate",
            Self::UiTypeText => "ui.type_text",
            Self::BrowserNavigate => "browser.navigate",
            Self::DocumentCreate => "document.create",
            Self::DocumentEdit => "document.edit",
            Self::WebSearch => "web.search",
            Self::WorkspaceRead => "workspace.read",
            Self::WorkspaceWrite => "workspace.write",
        }
    }
}

pub fn load_manifest_from_file(path: &Path) -> Result<SkillManifest> {
    read_manifest_file(path)
}

pub fn validate_manifest_file(path: &Path) -> Result<(String, String, usize)> {
    let manifest = read_manifest_file(path)?;
    Ok((manifest.id, manifest.version, manifest.steps.len()))
}

pub(super) fn load_skill_file(path: &Path) -> Result<(SkillManifest, Vec<u8>)> {
    let contents = read_manifest_bytes(path)?;
    let manifest = parse_manifest(&contents)
        .with_context(|| format!("Invalid skill manifest {}", path.display()))?;
    Ok((manifest, contents))
}

fn read_manifest_file(path: &Path) -> Result<SkillManifest> {
    let contents = read_manifest_bytes(path)?;
    parse_manifest(&contents).with_context(|| format!("Invalid skill manifest {}", path.display()))
}

fn read_manifest_bytes(path: &Path) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("Could not inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("Skill manifest path must be a regular file, not a symlink or directory");
    }
    if metadata.len() > MAX_MANIFEST_BYTES as u64 {
        bail!("Skill manifest must be at most {MAX_MANIFEST_BYTES} bytes");
    }

    let contents = fs::read(path)
        .with_context(|| format!("Could not read skill manifest {}", path.display()))?;
    if contents.len() > MAX_MANIFEST_BYTES {
        bail!("Skill manifest must be at most {MAX_MANIFEST_BYTES} bytes");
    }
    Ok(contents)
}

fn parse_manifest(contents: &[u8]) -> Result<SkillManifest> {
    if contents.len() > MAX_MANIFEST_BYTES {
        bail!("Skill manifest must be at most {MAX_MANIFEST_BYTES} bytes");
    }
    let manifest: SkillManifest =
        serde_json::from_slice(contents).context("Skill manifest must be valid Version 1 JSON")?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

#[cfg(test)]
fn validate_navigation_skill(manifest: &SkillManifest) -> Result<()> {
    if manifest.platforms.len() != 1 || manifest.platforms[0] != "linux" {
        bail!("run-skill currently supports Linux manifests only");
    }
    if manifest.applications.len() != 1 || manifest.applications[0] != "firefox" {
        bail!("run-skill currently supports Firefox-only manifests");
    }
    if manifest.capabilities.len() != 2
        || !manifest
            .capabilities
            .contains(&SkillCapability::BrowserNavigate)
        || !manifest.capabilities.contains(&SkillCapability::UiObserve)
    {
        bail!("run-skill requires only 'browser.navigate' and 'ui.observe' capabilities");
    }
    if manifest.steps.len() != 1 || manifest.steps[0].operation != SkillOperation::BrowserNavigate {
        bail!("run-skill supports exactly one browser.navigate step");
    }
    if manifest.verification.len() != 1
        || manifest.verification[0].condition != VerificationCondition::UrlExactMatches
    {
        bail!("run-skill requires exactly one url_exact_matches verification");
    }
    Ok(())
}

fn validate_manifest(manifest: &SkillManifest) -> Result<()> {
    if manifest.format_version != 1 {
        bail!(
            "Unsupported skill format version {}",
            manifest.format_version
        );
    }
    if !is_manifest_id(&manifest.id) {
        bail!("Skill ID must match ^[a-z][a-z0-9._-]{{2,63}}$");
    }
    if !is_semver(&manifest.version) {
        bail!("Skill version must be a semantic version without build metadata");
    }
    validate_bounded_text(&manifest.name, 1, 120, "Skill name")?;
    validate_bounded_text(&manifest.description, 1, 1000, "Skill description")?;
    if let Some(domain) = &manifest.domain {
        validate_bounded_text(domain, 1, 64, "Skill domain")?;
    }
    if manifest.tags.len() > MAX_TAGS {
        bail!("Skill tags must contain at most {MAX_TAGS} entries");
    }
    for tag in &manifest.tags {
        validate_bounded_text(tag, 1, 64, "Skill tag")?;
    }
    if let Some(guidance) = &manifest.guidance {
        validate_bounded_text(guidance, 1, MAX_GUIDANCE_CHARS, "Skill guidance")?;
    }
    validate_string_list(&manifest.preconditions, "Skill preconditions")?;
    validate_string_list(&manifest.limitations, "Skill limitations")?;

    if manifest.platforms.is_empty()
        || manifest
            .platforms
            .iter()
            .any(|platform| platform != "linux")
    {
        bail!("Skill platforms must contain only the supported platform 'linux'");
    }
    ensure_unique(manifest.platforms.iter().map(String::as_str), "Platform")?;

    if manifest.applications.iter().any(|application| {
        !matches!(
            application.as_str(),
            "firefox" | "libreoffice-writer" | "workspace" | "web"
        )
    }) {
        bail!("Skill applications must use allow-listed IDs ('firefox', 'libreoffice-writer', 'workspace', or 'web')");
    }
    if manifest.applications.is_empty()
        && !manifest.steps.iter().all(|step| {
            matches!(
                step.operation,
                SkillOperation::WebSearch
                    | SkillOperation::WorkspaceRead
                    | SkillOperation::WorkspaceWrite
                    | SkillOperation::TaskVerify
            )
        })
    {
        bail!("Skills with desktop application steps must declare their target applications");
    }
    ensure_unique(
        manifest.applications.iter().map(String::as_str),
        "Application",
    )?;

    if manifest.capabilities.is_empty() {
        bail!("Skill must declare at least one capability");
    }
    ensure_unique(
        manifest
            .capabilities
            .iter()
            .map(|capability| capability.as_str()),
        "Capability",
    )?;

    if manifest.steps.is_empty() || manifest.steps.len() > MAX_STEPS {
        bail!("Skill must contain between 1 and {MAX_STEPS} steps");
    }
    let mut step_ids = HashSet::new();
    for step in &manifest.steps {
        if !is_step_id(&step.id) || !step_ids.insert(step.id.as_str()) {
            bail!("Step IDs must be unique and match ^[a-z][a-z0-9-]{{1,63}}$");
        }
        if step.max_retries > 2 {
            bail!("Step '{}' exceeds the retry limit of 2", step.id);
        }
        if step.parameters.len() > 20 {
            bail!("Step '{}' has more than 20 parameters", step.id);
        }
        if !manifest
            .capabilities
            .contains(&step.operation.required_capability())
        {
            bail!(
                "Step '{}' requires undeclared capability '{}'",
                step.id,
                step.operation.required_capability().as_str()
            );
        }
        validate_operation_compatibility(manifest, step)?;
    }

    if manifest.verification.is_empty() || manifest.verification.len() > MAX_VERIFICATIONS {
        bail!("Skill must contain between 1 and {MAX_VERIFICATIONS} verification checks");
    }
    let mut verification_ids = HashSet::new();
    for verification in &manifest.verification {
        if !is_step_id(&verification.id) || !verification_ids.insert(verification.id.as_str()) {
            bail!("Verification IDs must be unique and match ^[a-z][a-z0-9-]{{1,63}}$");
        }
        if verification.parameters.len() > 20 {
            bail!(
                "Verification '{}' has more than 20 parameters",
                verification.id
            );
        }
        if verification.condition == VerificationCondition::WindowTitleMatches {
            validate_window_title_verification(manifest, verification)?;
        }
        if verification.condition == VerificationCondition::UrlOriginMatches {
            validate_url_origin_verification(manifest, verification)?;
        }
        if verification.condition == VerificationCondition::DocumentTextContains {
            validate_document_text_verification(manifest, verification)?;
        }
    }
    if manifest
        .steps
        .iter()
        .any(|step| step.operation == SkillOperation::BrowserNavigate)
    {
        if !manifest.capabilities.contains(&SkillCapability::UiObserve) {
            bail!("browser.navigate verification requires the 'ui.observe' capability");
        }
        if !manifest.verification.iter().any(|verification| {
            verification.condition == VerificationCondition::UrlExactMatches
                && verification.parameters.len() == 1
                && verification
                    .parameters
                    .get("url_ref")
                    .and_then(Value::as_str)
                    == Some("task.url")
        }) {
            bail!("browser.navigate skills must verify the exact user-provided 'task.url'");
        }
    }
    Ok(())
}

fn validate_window_title_verification(
    manifest: &SkillManifest,
    verification: &SkillVerification,
) -> Result<()> {
    if verification.parameters.len() != 2 {
        bail!("window_title_matches must use only 'application' and 'title' parameters");
    }
    let application = verification
        .parameters
        .get("application")
        .and_then(Value::as_str)
        .context("window_title_matches requires an 'application' string parameter")?;
    if !matches!(application, "firefox" | "libreoffice-writer")
        || !manifest
            .applications
            .iter()
            .any(|declared| declared == application)
    {
        bail!("window_title_matches target must be an allow-listed, declared desktop application");
    }
    if !manifest.capabilities.contains(&SkillCapability::UiObserve) {
        bail!("window_title_matches requires the declared 'ui.observe' capability");
    }
    let title = verification
        .parameters
        .get("title")
        .and_then(Value::as_str)
        .context("window_title_matches requires an expected 'title' string parameter")?;
    crate::desktop::validate_window_title(title)
}

fn validate_url_origin_verification(
    manifest: &SkillManifest,
    verification: &SkillVerification,
) -> Result<()> {
    if verification.parameters.len() != 1
        || verification
            .parameters
            .get("url_ref")
            .and_then(Value::as_str)
            != Some("task.url")
    {
        bail!("url_origin_matches must use only the 'url_ref': 'task.url' parameter");
    }
    if !manifest
        .applications
        .iter()
        .any(|application| application == "firefox")
    {
        bail!("url_origin_matches requires Firefox to be a declared application");
    }
    if !manifest.capabilities.contains(&SkillCapability::UiObserve) {
        bail!("url_origin_matches requires the declared 'ui.observe' capability");
    }
    Ok(())
}

fn validate_document_text_verification(
    manifest: &SkillManifest,
    verification: &SkillVerification,
) -> Result<()> {
    if verification.parameters.len() != 2 {
        bail!("document_text_contains must use only 'application' and 'text' parameters");
    }
    if verification
        .parameters
        .get("application")
        .and_then(Value::as_str)
        != Some("libreoffice-writer")
        || !manifest
            .applications
            .iter()
            .any(|application| application == "libreoffice-writer")
    {
        bail!("document_text_contains requires a declared LibreOffice Writer application");
    }
    let expected_text = verification
        .parameters
        .get("text")
        .and_then(Value::as_str)
        .context("document_text_contains requires an expected 'text' string parameter")?;
    crate::desktop::validate_document_text_match(expected_text)?;
    if !manifest.capabilities.contains(&SkillCapability::UiObserve) {
        bail!("document_text_contains requires the declared 'ui.observe' capability");
    }
    Ok(())
}

fn validate_operation_compatibility(manifest: &SkillManifest, step: &SkillStep) -> Result<()> {
    match step.operation {
        SkillOperation::AppLaunch => {
            let application = step
                .parameters
                .get("application")
                .and_then(Value::as_str)
                .context("app.launch requires an application parameter")?;
            if !manifest
                .applications
                .iter()
                .any(|declared| declared == application)
            {
                bail!("app.launch target must be declared in the skill's applications");
            }
        }
        SkillOperation::BrowserNavigate => {
            if step.max_retries != 0 {
                bail!("browser.navigate steps must not retry automatically");
            }
            if !manifest
                .applications
                .iter()
                .any(|application| application == "firefox")
            {
                bail!("browser.navigate requires Firefox in the skill's applications");
            }
            let url_reference = step.parameters.get("url_ref").and_then(Value::as_str);
            if step.parameters.len() != 1 || url_reference != Some("task.url") {
                bail!("browser.navigate must use only the user-provided 'task.url' reference");
            }
        }
        SkillOperation::DocumentCreate | SkillOperation::DocumentEdit => {
            if !manifest
                .applications
                .iter()
                .any(|application| application == "libreoffice-writer")
            {
                bail!(
                    "{} requires LibreOffice Writer in the skill's applications",
                    step.operation.as_str()
                );
            }
        }
        SkillOperation::UiActivate => {
            if step.parameters.len() != 2 {
                bail!("ui.activate must use only 'application' and 'name' parameters");
            }
            let application = step
                .parameters
                .get("application")
                .and_then(Value::as_str)
                .context("ui.activate requires an 'application' string parameter")?;
            if !matches!(application, "firefox" | "libreoffice-writer")
                || !manifest
                    .applications
                    .iter()
                    .any(|declared| declared == application)
            {
                bail!("ui.activate target must be an allow-listed, declared desktop application");
            }
            let name = step
                .parameters
                .get("name")
                .and_then(Value::as_str)
                .context("ui.activate requires an exact accessible button 'name'")?;
            crate::desktop::validate_accessible_button_name(name)?;
            if !manifest.capabilities.contains(&SkillCapability::UiObserve) {
                bail!("ui.activate also requires the declared 'ui.observe' capability");
            }
            if step.max_retries != 0 {
                bail!("ui.activate steps must not retry automatically");
            }
        }
        SkillOperation::UiTypeText => {
            if step.parameters.len() != 3 {
                bail!("ui.type_text must use only 'application', 'name', and 'text' parameters");
            }
            let application = step
                .parameters
                .get("application")
                .and_then(Value::as_str)
                .context("ui.type_text requires an 'application' string parameter")?;
            if !matches!(application, "firefox" | "libreoffice-writer")
                || !manifest
                    .applications
                    .iter()
                    .any(|declared| declared == application)
            {
                bail!("ui.type_text target must be an allow-listed, declared desktop application");
            }
            let name = step
                .parameters
                .get("name")
                .and_then(Value::as_str)
                .context("ui.type_text requires an exact accessible text-entry 'name'")?;
            crate::desktop::validate_accessible_text_entry_name(name)?;
            let text = step
                .parameters
                .get("text")
                .and_then(Value::as_str)
                .context("ui.type_text requires a reviewed 'text' string parameter")?;
            crate::desktop::validate_ui_text(text)?;
            if !manifest.capabilities.contains(&SkillCapability::UiObserve) {
                bail!("ui.type_text also requires the declared 'ui.observe' capability");
            }
            if step.max_retries != 0 {
                bail!("ui.type_text steps must not retry automatically");
            }
        }
        SkillOperation::WorkspaceRead => {
            if step.parameters.len() != 1 {
                bail!("workspace.read must use only a relative 'path' parameter");
            }
            let path = step
                .parameters
                .get("path")
                .and_then(Value::as_str)
                .context("workspace.read requires a relative 'path' string parameter")?;
            validate_workspace_relative_path(path)?;
        }
        SkillOperation::WorkspaceWrite => {
            if step.parameters.len() != 2 {
                bail!("workspace.write must use only relative 'path' and 'contents' parameters");
            }
            let path = step
                .parameters
                .get("path")
                .and_then(Value::as_str)
                .context("workspace.write requires a relative 'path' string parameter")?;
            let contents = step
                .parameters
                .get("contents")
                .and_then(Value::as_str)
                .context("workspace.write requires a UTF-8 'contents' string parameter")?;
            validate_workspace_write(path, contents)?;
            if step.max_retries != 0 {
                bail!("workspace.write steps must not retry automatically");
            }
        }
        SkillOperation::UiObserve | SkillOperation::WebSearch | SkillOperation::TaskVerify => {}
    }
    Ok(())
}

pub(crate) fn validate_workspace_relative_path(path: &str) -> Result<()> {
    const MAX_WORKSPACE_PATH_BYTES: usize = 512;

    if path.is_empty() || path.len() > MAX_WORKSPACE_PATH_BYTES {
        bail!("Workspace path must contain between 1 and {MAX_WORKSPACE_PATH_BYTES} bytes");
    }
    if path.contains('\\') || path.chars().any(char::is_control) {
        bail!("Workspace path must not contain backslashes or control characters");
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || component == "." || component == "..")
    {
        bail!("Workspace path must contain only normal relative path components");
    }
    Ok(())
}

pub(crate) fn validate_workspace_write(path: &str, contents: &str) -> Result<()> {
    validate_workspace_relative_path(path)?;
    if path.contains('/') {
        bail!("workspace.write can create files only in the workspace root");
    }
    if contents.len() > MAX_WORKSPACE_WRITE_BYTES {
        bail!("Workspace content exceeds the {MAX_WORKSPACE_WRITE_BYTES}-byte write limit");
    }
    Ok(())
}

fn validate_string_list(values: &[String], label: &str) -> Result<()> {
    for value in values {
        validate_bounded_text(value, 1, 500, label)?;
    }
    Ok(())
}

fn validate_bounded_text(value: &str, minimum: usize, maximum: usize, label: &str) -> Result<()> {
    let length = value.chars().count();
    if !(minimum..=maximum).contains(&length) {
        bail!("{label} must contain between {minimum} and {maximum} characters");
    }
    Ok(())
}

fn ensure_unique<'a>(values: impl IntoIterator<Item = &'a str>, label: &str) -> Result<()> {
    let mut seen = HashSet::new();
    if values.into_iter().any(|value| !seen.insert(value)) {
        bail!("{label} values must be unique");
    }
    Ok(())
}

fn is_manifest_id(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        })
}

fn is_step_id(value: &str) -> bool {
    (2..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_semver(value: &str) -> bool {
    let (core, prerelease) = match value.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (value, None),
    };
    if prerelease.is_some_and(|prerelease| {
        prerelease.is_empty()
            || !prerelease
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    }) {
        return false;
    }

    let components: Vec<_> = core.split('.').collect();
    components.len() == 3
        && components.iter().all(|component| {
            !component.is_empty()
                && component.bytes().all(|byte| byte.is_ascii_digit())
                && (component == &"0" || !component.starts_with('0'))
        })
}

#[cfg(test)]
mod tests {
    use super::{
        parse_manifest, validate_navigation_skill, validate_workspace_write, SkillOperation,
        MAX_WORKSPACE_WRITE_BYTES,
    };
    use serde_json::{json, Value};

    fn valid_manifest() -> Value {
        json!({
            "format_version": 1,
            "id": "browser.open-url",
            "version": "1.0.0",
            "name": "Open a URL in Firefox",
            "description": "Open a task-provided URL in Firefox.",
            "platforms": ["linux"],
            "applications": ["firefox"],
            "preconditions": ["The user supplied the URL."],
            "capabilities": ["browser.navigate", "ui.observe"],
            "steps": [{
                "id": "open-url",
                "operation": "browser.navigate",
                "parameters": {"url_ref": "task.url"},
                "max_retries": 0
            }],
            "verification": [{
                "id": "url-visible",
                "condition": "url_exact_matches",
                "parameters": {"url_ref": "task.url"}
            }],
            "limitations": ["Does not interact with the page."]
        })
    }

    #[test]
    fn accepts_a_bounded_user_url_navigation_manifest() {
        let contents = serde_json::to_vec(&valid_manifest()).unwrap();
        let manifest = parse_manifest(&contents).unwrap();
        assert_eq!(manifest.steps[0].operation, SkillOperation::BrowserNavigate);
        assert!(validate_navigation_skill(&manifest).is_ok());
    }

    #[test]
    fn rejects_unknown_fields_and_embedded_navigation_targets() {
        let mut manifest = valid_manifest();
        manifest["unexpected"] = json!(true);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        let mut manifest = valid_manifest();
        manifest["steps"][0]["parameters"] = json!({"url": "https://example.com"});
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn requires_declared_capabilities_and_a_verification_check() {
        let mut manifest = valid_manifest();
        manifest["capabilities"] = json!(["ui.observe"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        let mut manifest = valid_manifest();
        manifest["verification"] = json!([]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        let mut manifest = valid_manifest();
        manifest["capabilities"] = json!(["browser.navigate"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn navigation_skill_requires_exact_url_verification() {
        let mut manifest = valid_manifest();
        manifest["verification"][0]["condition"] = json!("url_origin_matches");
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn url_origin_verification_requires_task_url_firefox_and_observation() {
        let mut manifest = valid_manifest();
        manifest["steps"][0] = json!({
            "id": "verify-origin",
            "operation": "task.verify",
            "parameters": {},
            "max_retries": 0
        });
        manifest["verification"][0] = json!({
            "id": "url-origin",
            "condition": "url_origin_matches",
            "parameters": {"url_ref": "task.url"}
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_ok());

        manifest["verification"][0]["parameters"]["extra"] = json!(true);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"] = json!({"url_ref": "https://example.com"});
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"] = json!({"url_ref": "task.url"});
        manifest["capabilities"] = json!(["browser.navigate"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["capabilities"] = json!(["ui.observe"]);
        manifest["applications"] = json!(["libreoffice-writer"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn document_text_verification_requires_writer_observation_and_bounded_text() {
        let mut manifest = valid_manifest();
        manifest["applications"] = json!(["libreoffice-writer"]);
        manifest["capabilities"] = json!(["ui.observe"]);
        manifest["steps"][0] = json!({
            "id": "verify-document",
            "operation": "task.verify",
            "parameters": {},
            "max_retries": 0
        });
        manifest["verification"][0] = json!({
            "id": "document-text",
            "condition": "document_text_contains",
            "parameters": {
                "application": "libreoffice-writer",
                "text": "reviewed phrase"
            }
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_ok());

        manifest["verification"][0]["parameters"]["extra"] = json!(true);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"] = json!({
            "application": "libreoffice-writer",
            "text": "x".repeat(513)
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"] = json!({
            "application": "firefox",
            "text": "reviewed phrase"
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"] = json!({
            "application": "libreoffice-writer",
            "text": "reviewed phrase"
        });
        manifest["applications"] = json!(["firefox"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["applications"] = json!(["libreoffice-writer"]);
        manifest["capabilities"] = json!(["app.launch"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn workspace_write_is_root_scoped_and_size_bounded() {
        assert!(validate_workspace_write("created.txt", "content").is_ok());
        assert!(validate_workspace_write("nested/created.txt", "content").is_err());
        assert!(validate_workspace_write("../outside.txt", "content").is_err());

        let maximum_contents = "x".repeat(MAX_WORKSPACE_WRITE_BYTES);
        assert!(validate_workspace_write("created.txt", &maximum_contents).is_ok());
        let oversized_contents = "x".repeat(MAX_WORKSPACE_WRITE_BYTES + 1);
        assert!(validate_workspace_write("created.txt", &oversized_contents).is_err());
    }

    #[test]
    fn ui_activate_requires_declared_observation_and_no_retries() {
        let mut manifest = valid_manifest();
        manifest["applications"] = json!(["firefox"]);
        manifest["capabilities"] = json!(["ui.activate", "ui.observe"]);
        manifest["steps"][0] = json!({
            "id": "click-save",
            "operation": "ui.activate",
            "parameters": {"application": "firefox", "name": "Save"},
            "max_retries": 0
        });
        manifest["verification"][0] = json!({
            "id": "saved-file",
            "condition": "file_exists",
            "parameters": {"path": "/tmp/saved.txt"}
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_ok());

        manifest["capabilities"] = json!(["ui.activate"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["capabilities"] = json!(["ui.activate", "ui.observe"]);
        manifest["steps"][0]["max_retries"] = json!(1);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["steps"][0]["max_retries"] = json!(0);
        manifest["steps"][0]["parameters"]["application"] = json!("writer");
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn ui_type_text_requires_declared_observation_and_bounded_text() {
        let mut manifest = valid_manifest();
        manifest["applications"] = json!(["firefox"]);
        manifest["capabilities"] = json!(["ui.type_text", "ui.observe"]);
        manifest["steps"][0] = json!({
            "id": "fill-search",
            "operation": "ui.type_text",
            "parameters": {
                "application": "firefox",
                "name": "Search",
                "text": "reviewed query"
            },
            "max_retries": 0
        });
        manifest["verification"][0] = json!({
            "id": "search-file",
            "condition": "file_exists",
            "parameters": {"path": "/tmp/search-result.txt"}
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_ok());

        manifest["capabilities"] = json!(["ui.type_text"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["capabilities"] = json!(["ui.type_text", "ui.observe"]);
        manifest["steps"][0]["max_retries"] = json!(1);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["steps"][0]["max_retries"] = json!(0);
        manifest["steps"][0]["parameters"]["text"] = json!("line one\nline two");
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn window_title_verification_requires_declared_target_and_observation() {
        let mut manifest = valid_manifest();
        manifest["applications"] = json!(["firefox"]);
        manifest["capabilities"] = json!(["ui.observe"]);
        manifest["steps"][0] = json!({
            "id": "verify-window",
            "operation": "task.verify",
            "parameters": {},
            "max_retries": 0
        });
        manifest["verification"][0] = json!({
            "id": "window-title",
            "condition": "window_title_matches",
            "parameters": {"application": "firefox", "title": "Mozilla Firefox"}
        });
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_ok());

        manifest["capabilities"] = json!([]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["capabilities"] = json!(["ui.observe"]);
        manifest["verification"][0]["parameters"]["application"] = json!("libreoffice-writer");
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"]["application"] = json!("firefox");
        manifest["verification"][0]["parameters"]["unexpected"] = json!(true);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        manifest["verification"][0]["parameters"] =
            json!({"application": "firefox", "title": "unsafe\nwindow"});
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn runner_rejects_manifests_with_multiple_actions() {
        let mut manifest = valid_manifest();
        manifest["steps"].as_array_mut().unwrap().push(json!({
            "id": "observe-firefox",
            "operation": "ui.observe",
            "parameters": {},
            "max_retries": 0
        }));
        let manifest = parse_manifest(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(validate_navigation_skill(&manifest).is_err());
    }

    #[test]
    fn rejects_unsupported_platforms_and_retry_counts() {
        let mut manifest = valid_manifest();
        manifest["platforms"] = json!(["linux", "windows"]);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());

        let mut manifest = valid_manifest();
        manifest["steps"][0]["max_retries"] = json!(3);
        assert!(parse_manifest(&serde_json::to_vec(&manifest).unwrap()).is_err());
    }

    #[test]
    fn rejects_oversized_manifest_files() {
        let contents = vec![b' '; 64 * 1024 + 1];
        assert!(parse_manifest(&contents).is_err());
    }

    #[test]
    fn accepts_domain_coding_and_web_skills_with_retrieval_metadata() {
        let coding_manifest = json!({
            "format_version": 1,
            "id": "coding.rust-refactor",
            "version": "1.0.0",
            "name": "Refactor Rust code",
            "description": "Read and update Rust modules in the workspace.",
            "domain": "coding",
            "tags": ["rust", "coding", "refactor"],
            "guidance": "Inspect existing tests before editing code.",
            "platforms": ["linux"],
            "applications": [],
            "preconditions": ["Workspace is open."],
            "capabilities": ["workspace.read", "workspace.write"],
            "steps": [{
                "id": "read-src",
                "operation": "workspace.read",
                "parameters": {"path": "src/main.rs"},
                "max_retries": 0
            }],
            "verification": [{
                "id": "file-present",
                "condition": "file_exists",
                "parameters": {}
            }],
            "limitations": ["Scoped to active workspace."]
        });
        let parsed = parse_manifest(&serde_json::to_vec(&coding_manifest).unwrap()).unwrap();
        assert_eq!(parsed.domain.as_deref(), Some("coding"));
        assert_eq!(parsed.tags, vec!["rust", "coding", "refactor"]);

        let mut invalid_path = coding_manifest.clone();
        invalid_path["steps"][0]["parameters"]["path"] = json!("../outside.txt");
        assert!(parse_manifest(&serde_json::to_vec(&invalid_path).unwrap()).is_err());

        let mut bad_guidance = coding_manifest.clone();
        bad_guidance["guidance"] = json!("x".repeat(4001));
        assert!(parse_manifest(&serde_json::to_vec(&bad_guidance).unwrap()).is_err());
    }
}
