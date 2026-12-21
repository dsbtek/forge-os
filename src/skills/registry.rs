use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

use super::manifest::load_navigation_skill_file;

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct InstalledSkill {
    pub id: String,
    pub version: String,
}

pub fn install_navigation_skill(path: &Path) -> Result<InstalledSkill> {
    install_navigation_skill_at(path, &skills_directory()?)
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

pub fn resolve_navigation_skill_for_task(task: &str) -> Result<(InstalledSkill, PathBuf)> {
    resolve_navigation_skill_for_task_at(task, &skills_directory()?)
}

fn install_navigation_skill_at(path: &Path, directory: &Path) -> Result<InstalledSkill> {
    let (id, version, contents) = load_navigation_skill_file(path)?;
    ensure_private_directory(directory, "skill registry")?;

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

    Ok(InstalledSkill { id, version })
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
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }

        let (id, version, _) = load_navigation_skill_file(&path)
            .with_context(|| format!("Invalid installed skill {}", path.display()))?;
        let expected_filename = format!("{id}-{version}.json");
        if entry.file_name().to_str() != Some(expected_filename.as_str()) {
            bail!(
                "Installed skill {} must be named {expected_filename}",
                path.display()
            );
        }
        skills.push((InstalledSkill { id, version }, path));
    }
    skills.sort_by(|(left, _), (right, _)| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.version.cmp(&right.version))
    });
    Ok(skills)
}

fn skills_directory() -> Result<PathBuf> {
    Ok(data_home_directory()?.join("forgeos").join("skills"))
}

fn resolve_installed_skill_at(directory: &Path, id: &str, version: &str) -> Result<PathBuf> {
    list_installed_skills_at(directory)?
        .into_iter()
        .find_map(|(skill, path)| (skill.id == id && skill.version == version).then_some(path))
        .with_context(|| format!("No installed skill matches {id}@{version}"))
}

fn resolve_navigation_skill_for_task_at(
    task: &str,
    directory: &Path,
) -> Result<(InstalledSkill, PathBuf)> {
    if !is_supported_navigation_task(task) {
        bail!("No supported skill matches this task. Current task matching only supports explicit Firefox/browser navigation requests.");
    }

    let candidates = list_installed_skills_at(directory)?;
    match candidates.as_slice() {
        [] => bail!("No supported navigation skills are installed"),
        [(skill, path)] => Ok((
            InstalledSkill {
                id: skill.id.clone(),
                version: skill.version.clone(),
            },
            path.clone(),
        )),
        _ => {
            let versions = candidates
                .iter()
                .map(|(skill, _)| format!("{}@{}", skill.id, skill.version))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "Task matches multiple installed navigation skill versions ({versions}); choose one with run-installed-skill"
            )
        }
    }
}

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
        install_navigation_skill_at, list_installed_skills_at, resolve_installed_skill_at,
        resolve_navigation_skill_for_task_at,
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

        let installed = install_navigation_skill_at(&source, &registry).unwrap();
        assert_eq!(installed.id, "browser.open-url");
        assert_eq!(installed.version, "1.0.0");

        let listed = list_installed_skills_at(&registry).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, installed);
        assert_eq!(
            resolve_installed_skill_at(&registry, "browser.open-url", "1.0.0").unwrap(),
            listed[0].1
        );
        assert!(resolve_installed_skill_at(&registry, "browser.open-url", "2.0.0").is_err());
        assert!(install_navigation_skill_at(&source, &registry).is_err());

        fs::write(&next_source, navigation_manifest("2.0.0")).unwrap();
        let next = install_navigation_skill_at(&next_source, &registry).unwrap();
        assert_eq!(next.version, "2.0.0");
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

        install_navigation_skill_at(&source, &registry).unwrap();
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
        install_navigation_skill_at(&source, &registry).unwrap();

        assert!(resolve_navigation_skill_for_task_at("Open Firefox", &registry).is_ok());
        assert!(resolve_navigation_skill_for_task_at("Open Writer", &registry).is_err());
        assert!(
            resolve_navigation_skill_for_task_at("Submit this form in Firefox", &registry).is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_matching_refuses_ambiguous_installed_versions() {
        let root = test_directory();
        let source = root.join("source.json");
        let next_source = root.join("source-next.json");
        let registry = root.join("registry");
        fs::write(&source, navigation_manifest("1.0.0")).unwrap();
        fs::write(&next_source, navigation_manifest("2.0.0")).unwrap();
        install_navigation_skill_at(&source, &registry).unwrap();
        install_navigation_skill_at(&next_source, &registry).unwrap();

        assert!(resolve_navigation_skill_for_task_at("Navigate Firefox", &registry).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
