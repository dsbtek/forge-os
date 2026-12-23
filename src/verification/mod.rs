use std::{fs, path::Path};

use anyhow::{bail, Context, Result};

use crate::{
    desktop::{self, LaunchTarget, NavigationVerification},
    policy::tool_config::{self, ToolId},
    skills::manifest::{SkillVerification, VerificationCondition},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckStatus {
    Verified,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckOutcome {
    pub id: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Run a single declared verification check with appropriate policy authorization.
pub async fn run_check<F>(
    verification: &SkillVerification,
    task_url: Option<&str>,
    confirm_observation_fn: F,
) -> Result<CheckOutcome>
where
    F: FnOnce(&str) -> Result<bool>,
{
    match verification.condition {
        VerificationCondition::UrlExactMatches => {
            let expected_url = task_url.context("url_exact_matches requires a task URL")?;
            let summary = format!("Verify Firefox address bar matches {expected_url}");
            let authorized = tool_config::authorize_tool(ToolId::UiObserve, &summary, || {
                confirm_observation_fn(&summary)
            })?;
            if !authorized {
                return Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Skipped,
                    detail: "Address-bar verification declined by user".to_owned(),
                });
            }
            match desktop::verify_navigation(expected_url).await? {
                NavigationVerification::Verified => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Verified,
                    detail: "Firefox address bar exactly matches requested URL".to_owned(),
                }),
                NavigationVerification::Mismatch => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: "Firefox address bar did not match requested URL".to_owned(),
                }),
                NavigationVerification::AddressBarNotFound => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: "Firefox accessible address bar could not be identified".to_owned(),
                }),
            }
        }
        VerificationCondition::UrlOriginMatches => {
            if verification.parameters.len() != 1
                || verification
                    .parameters
                    .get("url_ref")
                    .and_then(|value| value.as_str())
                    != Some("task.url")
            {
                bail!("url_origin_matches must use only the 'url_ref': 'task.url' parameter");
            }
            let expected_url = task_url.context("url_origin_matches requires a task URL")?;
            desktop::normalize_navigation_url(expected_url)?;
            let summary = "Verify Firefox address bar origin matches the task URL origin";
            let authorized = tool_config::authorize_tool(ToolId::UiObserve, summary, || {
                confirm_observation_fn(summary)
            })?;
            if !authorized {
                return Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Skipped,
                    detail: "URL-origin verification declined by user".to_owned(),
                });
            }
            match desktop::verify_navigation_origin(expected_url).await? {
                NavigationVerification::Verified => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Verified,
                    detail: "Firefox address-bar origin matches the task URL origin".to_owned(),
                }),
                NavigationVerification::Mismatch => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: "Firefox address-bar origin did not match the task URL origin"
                        .to_owned(),
                }),
                NavigationVerification::AddressBarNotFound => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: "Firefox accessible address bar could not be identified".to_owned(),
                }),
            }
        }
        VerificationCondition::WindowTitleMatches => {
            let (target, expected_title) = parse_window_title_verification(verification)?;
            let summary = format!(
                "Verify active {} window title exactly matches {}",
                target.display_name(),
                serde_json::to_string(expected_title)?
            );
            let authorized = tool_config::authorize_tool(ToolId::UiObserve, &summary, || {
                confirm_observation_fn(&summary)
            })?;
            if !authorized {
                return Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Skipped,
                    detail: "Window-title verification declined by user".to_owned(),
                });
            }
            if desktop::verify_window_title(target, expected_title).await? {
                Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Verified,
                    detail: format!(
                        "Active {} window title exactly matches the expected title",
                        target.display_name()
                    ),
                })
            } else {
                Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: format!(
                        "Active {} window title did not exactly match the expected title",
                        target.display_name()
                    ),
                })
            }
        }
        VerificationCondition::FileExists => {
            let path = verification
                .parameters
                .get("path")
                .and_then(|v| v.as_str())
                .context("file_exists verification requires a 'path' string parameter")?;
            verify_regular_file_exists(&verification.id, Path::new(path))
        }
        VerificationCondition::DocumentTextContains => {
            let expected_text = parse_document_text_verification(verification)?;
            let summary = format!(
                "Verify active LibreOffice Writer document contains {}",
                serde_json::to_string(expected_text)?
            );
            let authorized = tool_config::authorize_tool(ToolId::UiObserve, &summary, || {
                confirm_observation_fn(&summary)
            })?;
            if !authorized {
                return Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Skipped,
                    detail: "Document-text verification declined by user".to_owned(),
                });
            }
            match desktop::verify_document_text_contains(expected_text).await? {
                desktop::DocumentTextVerification::Match => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Verified,
                    detail: "Active LibreOffice Writer document contains the expected text"
                        .to_owned(),
                }),
                desktop::DocumentTextVerification::Mismatch => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: "Active LibreOffice Writer document does not contain the expected text"
                        .to_owned(),
                }),
                desktop::DocumentTextVerification::DocumentTextNotFound => Ok(CheckOutcome {
                    id: verification.id.clone(),
                    status: CheckStatus::Failed,
                    detail: "LibreOffice Writer document text could not be identified".to_owned(),
                }),
            }
        }
    }
}

fn parse_window_title_verification(
    verification: &SkillVerification,
) -> Result<(LaunchTarget, &str)> {
    if verification.parameters.len() != 2 {
        bail!("window_title_matches must use only 'application' and 'title' parameters");
    }
    let application = verification
        .parameters
        .get("application")
        .and_then(|value| value.as_str())
        .context("window_title_matches requires an 'application' string parameter")?;
    let target = match application {
        "firefox" => LaunchTarget::Firefox,
        "libreoffice-writer" => LaunchTarget::Writer,
        other => bail!("Unsupported window-title verification target '{other}'"),
    };
    let expected_title = verification
        .parameters
        .get("title")
        .and_then(|value| value.as_str())
        .context("window_title_matches requires an expected 'title' string parameter")?;
    desktop::validate_window_title(expected_title)?;
    Ok((target, expected_title))
}

fn parse_document_text_verification(verification: &SkillVerification) -> Result<&str> {
    if verification.parameters.len() != 2
        || verification
            .parameters
            .get("application")
            .and_then(|value| value.as_str())
            != Some("libreoffice-writer")
    {
        bail!("document_text_contains must use only 'application': 'libreoffice-writer' and 'text' parameters");
    }
    let expected_text = verification
        .parameters
        .get("text")
        .and_then(|value| value.as_str())
        .context("document_text_contains requires an expected 'text' string parameter")?;
    desktop::validate_document_text_match(expected_text)?;
    Ok(expected_text)
}

fn verify_regular_file_exists(id: &str, path: &Path) -> Result<CheckOutcome> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(CheckOutcome {
            id: id.to_owned(),
            status: CheckStatus::Failed,
            detail: "Target path is a symlink rather than a regular file".to_owned(),
        }),
        Ok(meta) if meta.is_file() => Ok(CheckOutcome {
            id: id.to_owned(),
            status: CheckStatus::Verified,
            detail: format!("Verified regular file exists: {}", path.display()),
        }),
        Ok(_) => Ok(CheckOutcome {
            id: id.to_owned(),
            status: CheckStatus::Failed,
            detail: "Target path exists but is not a regular file".to_owned(),
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(CheckOutcome {
            id: id.to_owned(),
            status: CheckStatus::Failed,
            detail: format!("Expected file does not exist: {}", path.display()),
        }),
        Err(err) => Err(err).with_context(|| format!("Could not inspect {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Map;

    use super::{verify_regular_file_exists, CheckStatus};

    #[test]
    fn file_exists_verifies_regular_files_and_rejects_missing() {
        let dir = std::env::temp_dir().join(format!("forgeos-verify-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("output.txt");
        fs::write(&file, b"ok").unwrap();

        let ok = verify_regular_file_exists("check-1", &file).unwrap();
        assert_eq!(ok.status, CheckStatus::Verified);

        let missing = verify_regular_file_exists("check-2", &dir.join("missing.txt")).unwrap();
        assert_eq!(missing.status, CheckStatus::Failed);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_map_type_check() {
        let _ = Map::new();
    }
}
