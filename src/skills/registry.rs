use std::{
    fs,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

use super::manifest::{load_skill_file, SkillManifest};

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct InstalledSkill {
    pub id: String,
    pub version: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub tags: Vec<String>,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct ActiveSkillDocument {
    pub manifest: SkillManifest,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VersionSelections {
    format_version: u32,
    selections: Vec<VersionSelection>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VersionSelection {
    id: String,
    active_version: String,
    previous_version: Option<String>,
}

pub fn install_skill(path: &Path) -> Result<InstalledSkill> {
    install_skill_at(path, &skills_directory()?)
}

pub fn load_active_skill_documents() -> Result<Vec<ActiveSkillDocument>> {
    load_active_skill_documents_at(&skills_directory()?)
}

pub fn list_installed_skills() -> Result<Vec<InstalledSkill>> {
    Ok(list_installed_skills_at(&skills_directory()?)?
        .into_iter()
        .map(|(skill, _)| skill)
        .collect())
}

pub fn resolve_installed_skill(id: &str, version: &str) -> Result<PathBuf> {
    resolve_installed_skill_at(&skills_directory()?, id, version)
}

pub fn activate_skill_version(id: &str, version: &str) -> Result<InstalledSkill> {
    activate_skill_version_at(&skills_directory()?, id, version)
}

pub fn rollback_skill_version(id: &str) -> Result<InstalledSkill> {
    rollback_skill_version_at(&skills_directory()?, id)
}

fn install_skill_at(path: &Path, directory: &Path) -> Result<InstalledSkill> {
    let (manifest, contents) = load_skill_file(path)?;
    let id = manifest.id;
    let version = manifest.version;
    ensure_private_directory(directory, "skill registry")?;
    let mut selections = load_version_selections(directory)?;

    let filename = format!("{id}-{version}.json");
    let destination = directory.join(filename);
    let mut file = match create_private_file(&destination) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(
                "Skill {id}@{version} is already installed; installed versions cannot be overwritten"
            )
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Could not install skill {id}@{version} at {}",
                    destination.display()
                )
            })
        }
    };
    if let Err(error) = file.write_all(&contents).and_then(|()| file.sync_all()) {
        let cleanup = fs::remove_file(&destination);
        return match cleanup {
            Ok(()) => Err(error).with_context(|| {
                format!("Could not finish installing skill {id}@{version}")
            }),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not finish installing skill {id}@{version}; cleanup also failed: {cleanup_error}"
            )),
        };
    }

    if !selections.iter().any(|selection| selection.id == id) {
        selections.push(VersionSelection {
            id: id.clone(),
            active_version: version.clone(),
            previous_version: None,
        });
        if let Err(error) = save_version_selections(directory, &selections) {
            let cleanup = fs::remove_file(&destination);
            return match cleanup {
                Ok(()) => Err(error).context(format!(
                    "Could not select the initially installed version {id}@{version}"
                )),
                Err(cleanup_error) => Err(error).context(format!(
                    "Could not select the initially installed version {id}@{version}; installed-file cleanup also failed: {cleanup_error}"
                )),
            };
        }
    }

    list_installed_skills_at(directory)?
        .into_iter()
        .map(|(skill, _)| skill)
        .find(|skill| skill.id == id && skill.version == version)
        .with_context(|| format!("Installed skill {id}@{version} could not be listed"))
}

fn list_installed_skills_at(directory: &Path) -> Result<Vec<(InstalledSkill, PathBuf)>> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("Could not inspect skill registry {}", directory.display())
            })
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("Skill registry path must be a real directory, not a symlink or file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("Skill registry directory has permissions broader than 0700");
        }
    }

    let entries = fs::read_dir(directory)
        .with_context(|| format!("Could not read skill registry {}", directory.display()))?;
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| {
            format!(
                "Could not read an entry in skill registry {}",
                directory.display()
            )
        })?;
        let path = entry.path();
        if entry.file_name() == VERSION_SELECTIONS_FILENAME {
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }

        let (manifest, _) = load_skill_file(&path)
            .with_context(|| format!("Invalid installed skill {}", path.display()))?;
        let id = manifest.id;
        let version = manifest.version;
        let expected_filename = format!("{id}-{version}.json");
        if entry.file_name().to_str() != Some(expected_filename.as_str()) {
            bail!(
                "Installed skill {} must be named {expected_filename}",
                path.display()
            );
        }
        skills.push((
            InstalledSkill {
                id,
                version,
                name: manifest.name,
                domain: manifest.domain,
                tags: manifest.tags,
                active: false,
            },
            path,
        ));
    }
    let selections = load_version_selections(directory)?;
    let mut seen_ids = std::collections::HashSet::new();
    for selection in &selections {
        if !seen_ids.insert(selection.id.as_str()) {
            bail!("Skill version selections contain duplicate IDs");
        }
        if !skills
            .iter()
            .any(|(skill, _)| skill.id == selection.id && skill.version == selection.active_version)
        {
            bail!(
                "Active version {} for skill '{}' is not installed",
                selection.active_version,
                selection.id
            );
        }
        if let Some(previous_version) = &selection.previous_version {
            if !skills
                .iter()
                .any(|(skill, _)| skill.id == selection.id && skill.version == *previous_version)
            {
                bail!(
                    "Previous version {previous_version} for skill '{}' is not installed",
                    selection.id
                );
            }
        }
    }
    let active_flags: Vec<_> = skills
        .iter()
        .map(|(skill, _)| {
            let selection = selections.iter().find(|selection| selection.id == skill.id);
            if let Some(selection) = selection {
                selection.active_version == skill.version
            } else {
                skills
                    .iter()
                    .filter(|(candidate, _)| candidate.id == skill.id)
                    .count()
                    == 1
            }
        })
        .collect();
    for ((skill, _), active) in skills.iter_mut().zip(active_flags) {
        skill.active = active;
    }
    skills.sort_by(|(left, _), (right, _)| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.version.cmp(&right.version))
    });
    Ok(skills)
}

fn load_active_skill_documents_at(directory: &Path) -> Result<Vec<ActiveSkillDocument>> {
    let installed = list_installed_skills_at(directory)?;
    let mut active_docs = Vec::new();
    for (skill, path) in installed {
        if skill.active {
            let (manifest, _) = load_skill_file(&path)?;
            active_docs.push(ActiveSkillDocument { manifest, path });
        }
    }
    Ok(active_docs)
}

fn skills_directory() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("skills"))
}

fn activate_skill_version_at(directory: &Path, id: &str, version: &str) -> Result<InstalledSkill> {
    resolve_installed_skill_at(directory, id, version)?;
    let installed = list_installed_skills_at(directory)?;
    let current_version = installed
        .iter()
        .find(|(skill, _)| skill.id == id && skill.active)
        .map(|(skill, _)| skill.version.clone());
    let mut selections = load_version_selections(directory)?;
    match selections.iter_mut().find(|selection| selection.id == id) {
        Some(selection) if selection.active_version != version => {
            selection.previous_version =
                current_version.or_else(|| Some(selection.active_version.clone()));
            selection.active_version = version.to_owned();
        }
        Some(_) => {}
        None => selections.push(VersionSelection {
            id: id.to_owned(),
            active_version: version.to_owned(),
            previous_version: current_version,
        }),
    }
    save_version_selections(directory, &selections)?;
    list_installed_skills_at(directory)?
        .into_iter()
        .map(|(skill, _)| skill)
        .find(|skill| skill.id == id && skill.version == version)
        .with_context(|| format!("Activated skill {id}@{version} could not be listed"))
}

fn rollback_skill_version_at(directory: &Path, id: &str) -> Result<InstalledSkill> {
    list_installed_skills_at(directory)?;
    let mut selections = load_version_selections(directory)?;
    let selection = selections
        .iter_mut()
        .find(|selection| selection.id == id)
        .with_context(|| format!("Skill '{id}' has no version selection to roll back"))?;
    let previous_version = selection
        .previous_version
        .take()
        .with_context(|| format!("Skill '{id}' has no previous version to roll back to"))?;
    let current_version = std::mem::replace(&mut selection.active_version, previous_version);
    selection.previous_version = Some(current_version);
    save_version_selections(directory, &selections)?;
    let version = selections
        .iter()
        .find(|selection| selection.id == id)
        .map(|selection| selection.active_version.as_str())
        .context("Rolled-back skill selection disappeared")?;
    list_installed_skills_at(directory)?
        .into_iter()
        .map(|(skill, _)| skill)
        .find(|skill| skill.id == id && skill.version == version)
        .with_context(|| format!("Rolled-back skill {id}@{version} could not be listed"))
}

const VERSION_SELECTIONS_FILENAME: &str = "active-versions.state";

fn load_version_selections(directory: &Path) -> Result<Vec<VersionSelection>> {
    let path = directory.join(VERSION_SELECTIONS_FILENAME);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("Could not inspect skill selection state {}", path.display())
            })
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("Skill selection state must be a regular file, not a symlink or directory");
    }
    if metadata.len() > 64 * 1024 {
        bail!("Skill selection state must be at most 64 KiB");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("Skill selection state has permissions broader than 0600");
        }
    }
    let contents = fs::read(&path)
        .with_context(|| format!("Could not read skill selection state {}", path.display()))?;
    if contents.len() > 64 * 1024 {
        bail!("Skill selection state must be at most 64 KiB");
    }
    let state: VersionSelections = serde_json::from_slice(&contents)
        .context("Skill selection state is not valid ForgeOS JSON")?;
    if state.format_version != 1 {
        bail!(
            "Unsupported skill selection state version {}",
            state.format_version
        );
    }
    let mut seen_ids = std::collections::HashSet::new();
    for selection in &state.selections {
        if !seen_ids.insert(selection.id.as_str()) {
            bail!("Skill version selections contain duplicate IDs");
        }
        if selection.previous_version.as_deref() == Some(selection.active_version.as_str()) {
            bail!("A skill version cannot be both active and its own rollback target");
        }
    }
    Ok(state.selections)
}

fn save_version_selections(directory: &Path, selections: &[VersionSelection]) -> Result<()> {
    ensure_private_directory(directory, "skill registry")?;
    let path = directory.join(VERSION_SELECTIONS_FILENAME);
    let contents = serde_json::to_vec(&VersionSelections {
        format_version: 1,
        selections: selections.to_vec(),
    })
    .context("Could not serialize skill selection state")?;
    if contents.len() > 64 * 1024 {
        bail!("Skill selection state would exceed 64 KiB");
    }

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let (temporary_path, file) = (0..32)
        .find_map(|_| {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temp_path =
                directory.join(format!(".active-versions-{}-{id}.tmp", std::process::id()));
            match create_private_file(&temp_path) {
                Ok(file) => Some(Ok((temp_path, file))),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .context("Could not allocate a temporary skill selection file")??;
    write_and_replace(&temporary_path, path.as_path(), file, &contents)
}

fn write_and_replace(
    temporary_path: &Path,
    destination: &Path,
    mut file: File,
    contents: &[u8],
) -> Result<()> {
    let write_result = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let cleanup = fs::remove_file(temporary_path);
        return match cleanup {
            Ok(()) => Err(error).context("Could not write temporary skill selection file"),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not write temporary skill selection file; cleanup also failed: {cleanup_error}"
            )),
        };
    }
    if let Err(error) = fs::rename(temporary_path, destination) {
        let cleanup = fs::remove_file(temporary_path);
        return match cleanup {
            Ok(()) => Err(error).with_context(|| {
                format!(
                    "Could not atomically update skill selection state {}",
                    destination.display()
                )
            }),
            Err(cleanup_error) => Err(error).context(format!(
                "Could not update skill selection state {}; temporary-file cleanup also failed: {cleanup_error}",
                destination.display()
            )),
        };
    }
    Ok(())
}

fn resolve_installed_skill_at(directory: &Path, id: &str, version: &str) -> Result<PathBuf> {
    list_installed_skills_at(directory)?
        .into_iter()
        .find_map(|(skill, path)| (skill.id == id && skill.version == version).then_some(path))
        .with_context(|| format!("No installed skill matches {id}@{version}"))
}

#[cfg(test)]
fn resolve_navigation_skill_for_task_at(
    task: &str,
    directory: &Path,
) -> Result<(InstalledSkill, PathBuf)> {
    if !is_supported_navigation_task(task) {
        bail!("No supported skill matches this task. Current task matching only supports explicit Firefox/browser navigation requests.");
    }

    let installed = list_installed_skills_at(directory)?;
    if installed.is_empty() {
        bail!("No supported navigation skills are installed");
    }
    let candidates: Vec<_> = installed
        .into_iter()
        .filter(|(skill, _)| skill.active)
        .collect();
    match candidates.as_slice() {
        [] => bail!("No active supported navigation skill is installed; activate a version first"),
        [(skill, path)] => Ok((
            InstalledSkill {
                id: skill.id.clone(),
                version: skill.version.clone(),
                name: skill.name.clone(),
                domain: skill.domain.clone(),
                tags: skill.tags.clone(),
                active: skill.active,
            },
            path.clone(),
        )),
        _ => {
            let versions = candidates
                .iter()
                .map(|(skill, _)| format!("{}@{}", skill.id, skill.version))
                .collect::<Vec<_>>()
                .join(", ");
            bail!("Task matches multiple active navigation skills ({versions}); use an exact skill ID and version")
        }
    }
}

#[cfg(test)]
fn is_supported_navigation_task(task: &str) -> bool {
    let words: Vec<_> = task
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let requests_navigation = words
        .iter()
        .any(|word| matches!(word.as_str(), "open" | "navigate" | "visit" | "browse"));
    let identifies_browser = words
        .iter()
        .any(|word| matches!(word.as_str(), "firefox" | "browser"));
    requests_navigation && identifies_browser
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use serde_json::json;

    use super::{
        activate_skill_version_at, install_skill_at, list_installed_skills_at,
        resolve_installed_skill_at, resolve_navigation_skill_for_task_at,
        rollback_skill_version_at, VERSION_SELECTIONS_FILENAME,
    };

    fn test_directory() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "forgeos-registry-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn navigation_manifest(version: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "format_version": 1,
            "id": "browser.open-url",
            "version": version,
            "name": "Open a URL in Firefox",
            "description": "Open a user-provided URL in Firefox.",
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
        }))
        .unwrap()
    }

    #[test]
    fn installs_lists_and_resolves_an_immutable_skill_version() {
        let root = test_directory();
        let source = root.join("source.json");
        let next_source = root.join("source-next.json");
        let registry = root.join("registry");
        fs::write(&source, navigation_manifest("1.0.0")).unwrap();

        let installed = install_skill_at(&source, &registry).unwrap();
        assert_eq!(installed.id, "browser.open-url");
        assert_eq!(installed.version, "1.0.0");
        assert!(installed.active);

        let listed = list_installed_skills_at(&registry).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, installed);
        assert_eq!(
            resolve_installed_skill_at(&registry, "browser.open-url", "1.0.0").unwrap(),
            listed[0].1
        );
        assert!(resolve_installed_skill_at(&registry, "browser.open-url", "2.0.0").is_err());
        assert!(install_skill_at(&source, &registry).is_err());

        fs::write(&next_source, navigation_manifest("2.0.0")).unwrap();
        let next = install_skill_at(&next_source, &registry).unwrap();
        assert_eq!(next.version, "2.0.0");
        assert!(!next.active);
        assert_eq!(list_installed_skills_at(&registry).unwrap().len(), 2);
        assert!(resolve_installed_skill_at(&registry, "browser.open-url", "2.0.0").is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&registry).unwrap().permissions().mode() & 0o077,
                0
            );
            assert_eq!(
                fs::metadata(&listed[0].1).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn listing_reports_corrupt_installed_manifests() {
        let root = test_directory();
        let source = root.join("source.json");
        let registry = root.join("registry");
        fs::write(&source, navigation_manifest("1.0.0")).unwrap();

        install_skill_at(&source, &registry).unwrap();
        let installed = list_installed_skills_at(&registry).unwrap();
        let installed_path = installed.into_iter().next().unwrap().1;
        fs::write(installed_path, b"{").unwrap();

        assert!(list_installed_skills_at(&registry).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_registry_lists_no_skills() {
        let root = test_directory();
        assert!(list_installed_skills_at(&root.join("missing"))
            .unwrap()
            .is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_matching_requires_explicit_supported_navigation_intent() {
        let root = test_directory();
        let source = root.join("source.json");
        let registry = root.join("registry");
        fs::write(&source, navigation_manifest("1.0.0")).unwrap();
        install_skill_at(&source, &registry).unwrap();

        assert!(resolve_navigation_skill_for_task_at("Open Firefox", &registry).is_ok());
        assert!(resolve_navigation_skill_for_task_at("Open Writer", &registry).is_err());
        assert!(
            resolve_navigation_skill_for_task_at("Submit this form in Firefox", &registry).is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_matching_uses_the_active_version_and_supports_rollback() {
        let root = test_directory();
        let source = root.join("source.json");
        let next_source = root.join("source-next.json");
        let registry = root.join("registry");
        fs::write(&source, navigation_manifest("1.0.0")).unwrap();
        fs::write(&next_source, navigation_manifest("2.0.0")).unwrap();
        install_skill_at(&source, &registry).unwrap();
        install_skill_at(&next_source, &registry).unwrap();

        let (initial, _) =
            resolve_navigation_skill_for_task_at("Navigate Firefox", &registry).unwrap();
        assert_eq!(initial.version, "1.0.0");

        assert!(activate_skill_version_at(&registry, "browser.open-url", "9.0.0").is_err());
        let activated = activate_skill_version_at(&registry, "browser.open-url", "2.0.0").unwrap();
        assert!(activated.active);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let state_path = registry.join(VERSION_SELECTIONS_FILENAME);
            assert_eq!(
                fs::metadata(state_path).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        let (current, _) =
            resolve_navigation_skill_for_task_at("Navigate Firefox", &registry).unwrap();
        assert_eq!(current.version, "2.0.0");

        let rolled_back = rollback_skill_version_at(&registry, "browser.open-url").unwrap();
        assert_eq!(rolled_back.version, "1.0.0");
        let (current, _) =
            resolve_navigation_skill_for_task_at("Navigate Firefox", &registry).unwrap();
        assert_eq!(current.version, "1.0.0");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rollback_requires_a_previously_active_version() {
        let root = test_directory();
        let source = root.join("source.json");
        let registry = root.join("registry");
        fs::write(&source, navigation_manifest("1.0.0")).unwrap();
        install_skill_at(&source, &registry).unwrap();

        assert!(rollback_skill_version_at(&registry, "browser.open-url").is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
