use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::{
    agent::validator::RiskLevel,
    policy::tool_config::{ToolApprovalMode, ToolId},
};

const MAX_SKILL_MD_BYTES: usize = 64 * 1024;
const MAX_RESOURCE_BYTES: usize = 64 * 1024;

const ALLOWED_PLATFORMS: &[&str] = &["linux", "windows", "macos"];
const ALLOWED_SOURCES: &[&str] = &["bundled", "local", "draft", "registry"];
const ALLOWED_CAPABILITIES: &[&str] = &[
    "app.launch",
    "app.attach",
    "ui.snapshot",
    "ui.observe",
    "ui.click",
    "ui.type",
    "ui.key",
    "ui.scroll",
    "ui.select",
    "ui.focus",
    "ui.screenshot",
    "recipe.run",
    "browser.navigate",
    "browser.control",
    "shell.run",
    "fs.read",
    "fs.write",
    "fs.move",
    "workspace.read",
    "workspace.write",
    "net.fetch",
    "web.search",
    "mcp.call",
    "system.input",
    "input.type_human",
    "input.key",
    "input.mouse_move",
    "input.mouse_click",
    "input.mouse_scroll",
    "settings.read",
    "settings.write",
];

const REQUIRED_SECTIONS: &[&str] = &[
    "## When to use",
    "## Procedure",
    "## Tips and pitfalls",
    "## Success criteria",
];

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SkillProvenance {
    pub author: String,
    pub source: String,
    pub created: String,
}

/// Level 1 progressive disclosure: frontmatter metadata only.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SkillV2Metadata {
    pub format_version: u32,
    pub name: String,
    pub version: String,
    pub description: String,
    pub platforms: Vec<String>,
    pub applications: Vec<String>,
    pub capabilities: Vec<String>,
    pub risk_level: RiskLevel,
    pub dependencies: Vec<String>,
    pub tests: Vec<String>,
    pub provenance: SkillProvenance,
}

/// A validated SKILL.md package on disk (holds metadata only until body/resources are requested).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SkillV2Package {
    pub root: PathBuf,
    pub metadata: SkillV2Metadata,
    pub available_references: Vec<String>,
    pub available_recipes: Vec<String>,
}

/// Level 2 progressive disclosure: full Markdown instructions loaded on selection.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SkillV2Body {
    pub name: String,
    pub version: String,
    pub markdown: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityCheckResult {
    Allowed,
    Refused { blocked_capabilities: Vec<String> },
}

impl CapabilityCheckResult {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Check whether all declared capabilities of a skill are permitted by the user's tool policy.
/// A skill can never expand policy: if any declared capability maps to a `disabled` tool
/// (or an unimplemented/ungranted capability), the skill is refused with a clear list.
pub fn check_skill_capabilities(
    meta: &SkillV2Metadata,
    policy: &[(ToolId, ToolApprovalMode)],
) -> CapabilityCheckResult {
    let mut blocked = Vec::new();
    for cap in &meta.capabilities {
        if cap == "recipe.run" {
            continue;
        }
        match capability_to_tool_id(cap) {
            Some(tool_id) => {
                let mode = policy
                    .iter()
                    .find(|(id, _)| *id == tool_id)
                    .map(|(_, m)| *m)
                    .unwrap_or_else(|| tool_id.default_mode());
                if mode == ToolApprovalMode::Disabled {
                    blocked.push(format!("{cap} (disabled in tool-policy.json)"));
                }
            }
            None => {
                blocked.push(format!("{cap} (not yet granted/implemented by runtime)"));
            }
        }
    }
    if blocked.is_empty() {
        CapabilityCheckResult::Allowed
    } else {
        CapabilityCheckResult::Refused {
            blocked_capabilities: blocked,
        }
    }
}

pub fn capability_to_tool_id(cap: &str) -> Option<ToolId> {
    match cap {
        "app.launch" | "app.attach" => Some(ToolId::AppLaunch),
        "ui.observe" | "ui.snapshot" => Some(ToolId::UiObserve),
        "ui.click" | "ui.select" | "ui.focus" | "ui.scroll" => Some(ToolId::UiActivate),
        "ui.type" | "ui.key" => Some(ToolId::UiTypeText),
        "ui.screenshot" => Some(ToolId::UiScreenshot),
        "browser.navigate" => Some(ToolId::BrowserNavigate),
        "workspace.read" | "fs.read" => Some(ToolId::WorkspaceRead),
        "workspace.write" | "fs.write" => Some(ToolId::WorkspaceWrite),
        "fs.move" => Some(ToolId::FsMove),
        "shell.run" => Some(ToolId::ShellRun),
        "net.fetch" => Some(ToolId::NetFetch),
        "web.search" => Some(ToolId::WebSearch),
        "mcp.call" => Some(ToolId::McpCall),
        "system.input"
        | "input.type_human"
        | "input.key"
        | "input.mouse_move"
        | "input.mouse_click"
        | "input.mouse_scroll" => Some(ToolId::SystemInput),
        _ => None,
    }
}

/// Parse and validate a `SKILL.md` package directory (Level 1: metadata + directory inventory).
pub fn load_skill_package(dir: &Path) -> Result<SkillV2Package> {
    let dir_meta = fs::symlink_metadata(dir)
        .with_context(|| format!("Could not inspect skill directory {}", dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        bail!(
            "Skill package path {} must be a real directory, not a symlink",
            dir.display()
        );
    }

    let skill_md_path = dir.join("SKILL.md");
    let raw = read_regular_utf8(&skill_md_path, MAX_SKILL_MD_BYTES, "SKILL.md")?;
    let (metadata, _body) = parse_skill_markdown(&raw)?;

    if let Some(dir_name) = dir.file_name().and_then(|s| s.to_str()) {
        if dir_name != metadata.name {
            bail!(
                "Skill directory name '{}' does not match frontmatter name '{}'",
                dir_name,
                metadata.name
            );
        }
    }

    let available_references = list_subdir_files(&dir.join("references"))?;
    let available_recipes = list_subdir_files(&dir.join("recipes"))?;

    Ok(SkillV2Package {
        root: dir.to_path_buf(),
        metadata,
        available_references,
        available_recipes,
    })
}

/// Level 2 progressive disclosure: load the full Markdown body of a selected skill.
pub fn load_skill_body(pkg: &SkillV2Package) -> Result<SkillV2Body> {
    let raw = read_regular_utf8(&pkg.root.join("SKILL.md"), MAX_SKILL_MD_BYTES, "SKILL.md")?;
    let (_meta, body) = parse_skill_markdown(&raw)?;
    Ok(SkillV2Body {
        name: pkg.metadata.name.clone(),
        version: pkg.metadata.version.clone(),
        markdown: body.to_owned(),
    })
}

/// Level 3 progressive disclosure: read a reference file from `references/` on demand.
pub fn read_skill_reference(pkg: &SkillV2Package, reference_name: &str) -> Result<String> {
    validate_single_filename(reference_name, "reference")?;
    let path = pkg.root.join("references").join(reference_name);
    read_regular_utf8(&path, MAX_RESOURCE_BYTES, "skill reference")
}

/// Level 3 progressive disclosure: resolve a validated recipe path under `recipes/`.
pub fn resolve_skill_recipe_path(pkg: &SkillV2Package, recipe_name: &str) -> Result<PathBuf> {
    validate_single_filename(recipe_name, "recipe")?;
    if !recipe_name.ends_with(".json") {
        bail!("Skill recipe '{recipe_name}' must be a .json file");
    }
    let path = pkg.root.join("recipes").join(recipe_name);
    let meta = fs::symlink_metadata(&path)
        .with_context(|| format!("Skill recipe '{}' not found", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("Skill recipe must be a regular file, not a symlink");
    }
    Ok(path)
}

pub fn parse_skill_markdown(raw: &str) -> Result<(SkillV2Metadata, &str)> {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let rest = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
        .context("SKILL.md must start with a '---' YAML frontmatter delimiter")?;

    let (frontmatter_str, body) = split_frontmatter(rest)?;
    let metadata = parse_frontmatter(frontmatter_str)?;
    validate_required_sections(body)?;
    Ok((metadata, body.trim()))
}

fn split_frontmatter(after_open: &str) -> Result<(&str, &str)> {
    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare == "---" {
            let fm = &after_open[..offset];
            let body = &after_open[offset + line.len()..];
            return Ok((fm, body));
        }
        offset += line.len();
    }
    bail!("SKILL.md frontmatter is missing a closing '---' delimiter")
}

fn validate_required_sections(body: &str) -> Result<()> {
    let headings: HashSet<&str> = body.lines().map(str::trim).collect();
    for &required in REQUIRED_SECTIONS {
        if !headings.contains(required) {
            bail!("SKILL.md body is missing required section '{required}'");
        }
    }
    Ok(())
}

fn parse_frontmatter(fm: &str) -> Result<SkillV2Metadata> {
    let mut scalars: BTreeMap<String, String> = BTreeMap::new();
    let mut lists: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut provenance: BTreeMap<String, String> = BTreeMap::new();

    let mut active_block: Option<String> = None;

    for raw_line in fm.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();
        if indent > 0 {
            let Some(block_key) = active_block.as_deref() else {
                bail!("Unexpected indented line in SKILL.md frontmatter: '{trimmed}'");
            };
            if let Some(item) = trimmed.strip_prefix("- ") {
                lists
                    .entry(block_key.to_owned())
                    .or_default()
                    .push(unquote(item.trim()));
            } else if block_key == "provenance" {
                let (k, v) = split_key_value(trimmed)?;
                provenance.insert(k.to_owned(), unquote(v));
            } else if matches!(block_key, "inputs" | "outputs") {
                // Allowed nested I/O schema declarations (validated by key presence).
                continue;
            } else {
                bail!("Unexpected nested entry under '{block_key}' in SKILL.md frontmatter");
            }
            continue;
        }

        let (key, val) = split_key_value(trimmed)?;
        if !matches!(
            key,
            "format_version"
                | "name"
                | "version"
                | "description"
                | "platforms"
                | "applications"
                | "capabilities"
                | "risk_level"
                | "inputs"
                | "outputs"
                | "dependencies"
                | "tests"
                | "provenance"
        ) {
            bail!("Unknown field '{key}' in SKILL.md frontmatter");
        }

        if val.is_empty() {
            active_block = Some(key.to_owned());
        } else if val.starts_with('[') && val.ends_with(']') {
            active_block = None;
            lists.insert(key.to_owned(), parse_inline_list(val));
        } else {
            active_block = None;
            scalars.insert(key.to_owned(), unquote(val));
        }
    }

    let format_version: u32 = scalars
        .get("format_version")
        .context("SKILL.md frontmatter missing 'format_version'")?
        .parse()
        .context("'format_version' must be an integer")?;
    if format_version != 2 {
        bail!("Unsupported SKILL.md format_version {format_version} (expected 2)");
    }

    let name = scalars
        .get("name")
        .context("SKILL.md frontmatter missing 'name'")?
        .clone();
    validate_identifier(&name, "name")?;

    let version = scalars
        .get("version")
        .context("SKILL.md frontmatter missing 'version'")?
        .clone();
    validate_semver(&version)?;

    let description = scalars
        .get("description")
        .context("SKILL.md frontmatter missing 'description'")?
        .clone();
    if description.len() < 10 || description.len() > 280 {
        bail!("SKILL.md 'description' must be between 10 and 280 characters");
    }

    let platforms = lists
        .remove("platforms")
        .filter(|v| !v.is_empty())
        .context("SKILL.md frontmatter must declare at least one platform")?;
    for p in &platforms {
        if !ALLOWED_PLATFORMS.contains(&p.as_str()) {
            bail!("Unsupported platform '{p}' in SKILL.md frontmatter");
        }
    }

    let applications = lists.remove("applications").unwrap_or_default();
    for app in &applications {
        validate_identifier(app, "applications")?;
    }

    let capabilities = lists
        .remove("capabilities")
        .filter(|v| !v.is_empty())
        .context("SKILL.md frontmatter must declare at least one capability")?;
    for cap in &capabilities {
        if !ALLOWED_CAPABILITIES.contains(&cap.as_str()) {
            bail!("Unknown capability '{cap}' in SKILL.md frontmatter");
        }
    }

    let risk_level = match scalars
        .get("risk_level")
        .context("SKILL.md frontmatter missing 'risk_level'")?
        .as_str()
    {
        "low" => RiskLevel::Low,
        "medium" => RiskLevel::Medium,
        "high" => RiskLevel::High,
        other => bail!("Invalid risk_level '{other}' (expected low, medium, or high)"),
    };

    let min_required_risk = capabilities
        .iter()
        .map(|cap| capability_min_risk(cap))
        .max_by_key(|&r| risk_rank(r))
        .unwrap_or(RiskLevel::Low);
    if risk_rank(risk_level) < risk_rank(min_required_risk) {
        bail!(
            "SKILL.md declares risk_level '{}' which is below the minimum risk '{}' required by its capabilities",
            risk_label(risk_level),
            risk_label(min_required_risk)
        );
    }

    let dependencies = lists.remove("dependencies").unwrap_or_default();
    for dep in &dependencies {
        validate_identifier(dep, "dependencies")?;
    }

    let tests = lists.remove("tests").unwrap_or_default();
    for t in &tests {
        if !t.starts_with("tests/") || !t.ends_with(".json") || t.contains("..") {
            bail!("Invalid test path '{t}' (must match tests/<name>.json)");
        }
    }

    let author = provenance
        .remove("author")
        .filter(|s| !s.is_empty())
        .context("SKILL.md provenance missing 'author'")?;
    let source = provenance
        .remove("source")
        .context("SKILL.md provenance missing 'source'")?;
    if !ALLOWED_SOURCES.contains(&source.as_str()) {
        bail!("Invalid provenance.source '{source}'");
    }
    let created = provenance
        .remove("created")
        .context("SKILL.md provenance missing 'created'")?;
    if created.len() != 10 || !created.chars().enumerate().all(|(i, c)| match i {
        4 | 7 => c == '-',
        _ => c.is_ascii_digit(),
    }) {
        bail!("Invalid provenance.created '{created}' (expected YYYY-MM-DD)");
    }

    Ok(SkillV2Metadata {
        format_version,
        name,
        version,
        description,
        platforms,
        applications,
        capabilities,
        risk_level,
        dependencies,
        tests,
        provenance: SkillProvenance {
            author,
            source,
            created,
        },
    })
}

fn risk_rank(level: RiskLevel) -> u8 {
    match level {
        RiskLevel::Low => 0,
        RiskLevel::Medium => 1,
        RiskLevel::High => 2,
    }
}

fn risk_label(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
    }
}

/// Minimum risk level required for each declared capability (Decision D8 & tool-primitive-catalog.md).
pub fn capability_min_risk(capability: &str) -> RiskLevel {
    match capability {
        "shell.run" | "fs.move" | "settings.write" => RiskLevel::High,
        "app.launch"
        | "ui.click"
        | "ui.type"
        | "ui.key"
        | "ui.select"
        | "ui.screenshot"
        | "browser.navigate"
        | "browser.control"
        | "fs.write"
        | "workspace.write"
        | "mcp.call"
        | "system.input"
        | "input.type_human"
        | "input.key"
        | "input.mouse_click" => RiskLevel::Medium,
        _ => RiskLevel::Low,
    }
}

fn split_key_value(line: &str) -> Result<(&str, &str)> {
    let (k, v) = line
        .split_once(':')
        .with_context(|| format!("Expected 'key: value' in frontmatter line '{line}'"))?;
    Ok((k.trim(), v.trim()))
}

fn parse_inline_list(val: &str) -> Vec<String> {
    let inner = &val[1..val.len() - 1];
    inner
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(unquote)
        .collect()
}

fn unquote(s: &str) -> String {
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        s[1..s.len() - 1].to_owned()
    } else {
        s.to_owned()
    }
}

fn validate_identifier(value: &str, field: &str) -> Result<()> {
    let valid = (2..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase().then_some(()).or_else(|| value.as_bytes()[0].is_ascii_digit().then_some(())).is_some()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        bail!("Invalid identifier '{value}' for field '{field}'");
    }
    Ok(())
}

fn validate_semver(v: &str) -> Result<()> {
    let parts: Vec<&str> = v.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        bail!("Invalid semantic version '{v}'");
    }
    Ok(())
}

fn validate_single_filename(name: &str, kind: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        bail!("Invalid {kind} filename '{name}'");
    }
    Ok(())
}

fn read_regular_utf8(path: &Path, max_bytes: usize, label: &str) -> Result<String> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("Could not inspect {label} at {}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("{label} at {} must be a regular file, not a symlink", path.display());
    }
    if meta.len() > max_bytes as u64 {
        bail!("{label} at {} exceeds {max_bytes}-byte limit", path.display());
    }
    let bytes = fs::read(path)
        .with_context(|| format!("Could not read {label} at {}", path.display()))?;
    if bytes.len() > max_bytes {
        bail!("{label} at {} exceeds {max_bytes}-byte limit", path.display());
    }
    String::from_utf8(bytes)
        .with_context(|| format!("{label} at {} must be valid UTF-8", path.display()))
}

fn list_subdir_files(dir: &Path) -> Result<Vec<String>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("Subdirectory {} must not be a symlink", dir.display());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let m = fs::symlink_metadata(entry.path())?;
        if m.file_type().is_file() {
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::{check_skill_capabilities, parse_skill_markdown, CapabilityCheckResult};
    use crate::policy::tool_config::{ToolApprovalMode, ToolId};

    const SAMPLE: &str = r#"---
format_version: 2
name: writer-basics
version: 1.0.0
description: Create, edit, and save documents in LibreOffice Writer.
platforms: [linux]
applications: [libreoffice-writer]
capabilities: [app.launch, ui.snapshot]
risk_level: medium
provenance:
  author: bundled
  source: bundled
  created: "2026-12-24"
---

## When to use
Use for LibreOffice Writer documents.

## Procedure
1. Launch Writer and inspect the active window.

## Tips and pitfalls
- Watch for recovery dialogs.

## Success criteria
- Document text matches the user's request.
"#;

    #[test]
    fn parses_valid_skill_md_and_checks_capabilities() {
        let (meta, body) = parse_skill_markdown(SAMPLE).unwrap();
        assert_eq!(meta.name, "writer-basics");
        assert_eq!(meta.version, "1.0.0");
        assert!(body.contains("## Procedure"));

        let allow_policy = vec![
            (ToolId::AppLaunch, ToolApprovalMode::Ask),
            (ToolId::UiObserve, ToolApprovalMode::Ask),
        ];
        assert_eq!(
            check_skill_capabilities(&meta, &allow_policy),
            CapabilityCheckResult::Allowed
        );

        let deny_policy = vec![
            (ToolId::AppLaunch, ToolApprovalMode::Disabled),
            (ToolId::UiObserve, ToolApprovalMode::Ask),
        ];
        assert!(matches!(
            check_skill_capabilities(&meta, &deny_policy),
            CapabilityCheckResult::Refused { .. }
        ));
    }

    #[test]
    fn rejects_unknown_frontmatter_fields_and_missing_sections() {
        let bad_field = SAMPLE.replace("risk_level: medium", "risk_level: medium\nevil_flag: true");
        assert!(parse_skill_markdown(&bad_field).is_err());

        let missing_section = SAMPLE.replace("## Success criteria", "## Done");
        assert!(parse_skill_markdown(&missing_section).is_err());
    }

    #[test]
    fn enforces_skill_risk_floor_against_declared_capabilities() {
        let under_declared_medium = SAMPLE.replace("risk_level: medium", "risk_level: low");
        assert!(parse_skill_markdown(&under_declared_medium).is_err());

        let under_declared_high = SAMPLE.replace(
            "capabilities: [app.launch, ui.snapshot]",
            "capabilities: [shell.run]",
        );
        assert!(parse_skill_markdown(&under_declared_high).is_err());

        let valid_high = under_declared_high.replace("risk_level: medium", "risk_level: high");
        assert!(parse_skill_markdown(&valid_high).is_ok());
    }
}
