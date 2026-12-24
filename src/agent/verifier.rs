use std::{fs, path::Path, time::Duration};

use anyhow::Result;
use serde::Serialize;

use crate::{
    desktop::{self, DocumentTextVerification, LaunchTarget, NavigationVerification},
    model::provider::BoxFuture,
    skills::v2::SkillV2Body,
};

use super::validator::ValidatedToolCall;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct VerificationCheckEvidence {
    pub check: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VerificationOutcome {
    Verified {
        evidence: Vec<VerificationCheckEvidence>,
    },
    Failed {
        evidence: Vec<VerificationCheckEvidence>,
        feedback: String,
    },
    Inconclusive {
        evidence: Vec<VerificationCheckEvidence>,
        reason: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DerivedCheck {
    UrlMatches { url: String, origin_only: bool },
    FileExists { path: String },
    ActiveWindowReady { application: LaunchTarget },
    DocumentTextContains { expected: String },
}

#[derive(Clone, Debug)]
pub struct VerificationContext {
    pub derived_checks: Vec<DerivedCheck>,
}

/// Independent runtime verifier separated from the actor model.
/// Re-observes application/filesystem state rather than trusting the model's claim of success.
pub trait TaskVerifier: Send + Sync {
    fn verify<'a>(
        &'a self,
        ctx: &'a VerificationContext,
    ) -> BoxFuture<'a, Result<VerificationOutcome>>;
}

/// Derive concrete read-only checks from the actions executed during the run and any
/// `## Success criteria` hints declared in the loaded v2 skills.
pub fn derive_checks(
    executed_calls: &[ValidatedToolCall],
    loaded_skills: &[SkillV2Body],
) -> Vec<DerivedCheck> {
    let origin_only_hint = loaded_skills.iter().any(|s| {
        s.markdown.contains("url_origin_matches") && !s.markdown.contains("url_exact_matches")
    });

    let mut checks = Vec::new();
    for call in executed_calls {
        match call {
            ValidatedToolCall::BrowserNavigate { url } => {
                checks.push(DerivedCheck::UrlMatches {
                    url: url.clone(),
                    origin_only: origin_only_hint,
                });
            }
            ValidatedToolCall::WorkspaceWrite { path, .. } => {
                checks.push(DerivedCheck::FileExists { path: path.clone() });
            }
            ValidatedToolCall::AppLaunch { application }
            | ValidatedToolCall::AppAttach { application } => {
                let check = DerivedCheck::ActiveWindowReady {
                    application: *application,
                };
                if !checks.contains(&check) {
                    checks.push(check);
                }
            }
            ValidatedToolCall::UiType {
                application: LaunchTarget::Writer,
                text,
                ..
            } if text.chars().count() <= 512 => {
                checks.push(DerivedCheck::DocumentTextContains {
                    expected: text.clone(),
                });
            }
            _ => {}
        }
    }
    checks
}

/// Production runtime verifier that executes read-only checks against the filesystem and AT-SPI2.
pub struct RuntimeTaskVerifier {
    pub allow_ui_observation: bool,
}

impl TaskVerifier for RuntimeTaskVerifier {
    fn verify<'a>(
        &'a self,
        ctx: &'a VerificationContext,
    ) -> BoxFuture<'a, Result<VerificationOutcome>> {
        Box::pin(async move {
            if ctx.derived_checks.is_empty() {
                return Ok(VerificationOutcome::Inconclusive {
                    evidence: Vec::new(),
                    reason: "no_independent_checks_applicable".to_owned(),
                });
            }

            let mut evidence = Vec::new();
            let mut failed_details = Vec::new();
            let mut inconclusive_count = 0usize;

            for check in &ctx.derived_checks {
                match check {
                    DerivedCheck::FileExists { path } => {
                        let p = Path::new(path);
                        let passed = fs::symlink_metadata(p)
                            .map(|m| !m.file_type().is_symlink() && m.is_file())
                            .unwrap_or(false);
                        let detail = if passed {
                            format!("Verified regular file exists at '{path}'")
                        } else {
                            format!("Expected regular file '{path}' was not found")
                        };
                        if !passed {
                            failed_details.push(detail.clone());
                        }
                        evidence.push(VerificationCheckEvidence {
                            check: "file_exists".to_owned(),
                            passed,
                            detail,
                        });
                    }
                    DerivedCheck::ActiveWindowReady { application } => {
                        if !self.allow_ui_observation {
                            inconclusive_count += 1;
                            evidence.push(VerificationCheckEvidence {
                                check: "active_window_ready".to_owned(),
                                passed: false,
                                detail: format!(
                                    "Skipped AT-SPI check for {} (ui.observe not authorized)",
                                    application.display_name()
                                ),
                            });
                            continue;
                        }
                        let ready = desktop::wait_for_active_window(
                            *application,
                            Duration::from_secs(3),
                        )
                        .await
                        .unwrap_or(false);
                        let detail = if ready {
                            format!("Active {} window verified on AT-SPI", application.display_name())
                        } else {
                            format!(
                                "No active {} window found on AT-SPI within 3s",
                                application.display_name()
                            )
                        };
                        if !ready {
                            failed_details.push(detail.clone());
                        }
                        evidence.push(VerificationCheckEvidence {
                            check: "active_window_ready".to_owned(),
                            passed: ready,
                            detail,
                        });
                    }
                    DerivedCheck::UrlMatches { url, origin_only } => {
                        if !self.allow_ui_observation {
                            inconclusive_count += 1;
                            evidence.push(VerificationCheckEvidence {
                                check: if *origin_only {
                                    "url_origin_matches"
                                } else {
                                    "url_exact_matches"
                                }
                                .to_owned(),
                                passed: false,
                                detail: "Skipped Firefox address-bar check (ui.observe not authorized)".to_owned(),
                            });
                            continue;
                        }
                        let res = if *origin_only {
                            desktop::verify_navigation_origin(url).await
                        } else {
                            desktop::verify_navigation(url).await
                        };
                        let (passed, detail) = match res {
                            Ok(NavigationVerification::Verified) => {
                                (true, "Firefox address bar matches requested destination".to_owned())
                            }
                            Ok(NavigationVerification::Mismatch) => {
                                (false, "Firefox address bar did not match requested destination".to_owned())
                            }
                            Ok(NavigationVerification::AddressBarNotFound) => {
                                (false, "Firefox accessible address bar could not be identified".to_owned())
                            }
                            Err(err) => (false, format!("Firefox verification error: {err}")),
                        };
                        if !passed {
                            failed_details.push(detail.clone());
                        }
                        evidence.push(VerificationCheckEvidence {
                            check: if *origin_only {
                                "url_origin_matches"
                            } else {
                                "url_exact_matches"
                            }
                            .to_owned(),
                            passed,
                            detail,
                        });
                    }
                    DerivedCheck::DocumentTextContains { expected } => {
                        if !self.allow_ui_observation {
                            inconclusive_count += 1;
                            evidence.push(VerificationCheckEvidence {
                                check: "document_text_contains".to_owned(),
                                passed: false,
                                detail: "Skipped Writer text check (ui.observe not authorized)".to_owned(),
                            });
                            continue;
                        }
                        let (passed, detail) = match desktop::verify_document_text_contains(expected).await {
                            Ok(DocumentTextVerification::Match) => {
                                (true, "Writer document contains the expected text".to_owned())
                            }
                            Ok(DocumentTextVerification::Mismatch) => {
                                (false, "Writer document did not contain the expected text".to_owned())
                            }
                            Ok(DocumentTextVerification::DocumentTextNotFound) => {
                                (false, "Writer document text node was not found".to_owned())
                            }
                            Err(err) => (false, format!("Writer text check error: {err}")),
                        };
                        if !passed {
                            failed_details.push(detail.clone());
                        }
                        evidence.push(VerificationCheckEvidence {
                            check: "document_text_contains".to_owned(),
                            passed,
                            detail,
                        });
                    }
                }
            }

            if !failed_details.is_empty() {
                return Ok(VerificationOutcome::Failed {
                    evidence,
                    feedback: failed_details.join("; "),
                });
            }
            if inconclusive_count > 0 {
                return Ok(VerificationOutcome::Inconclusive {
                    evidence,
                    reason: "observation_checks_skipped".to_owned(),
                });
            }
            Ok(VerificationOutcome::Verified { evidence })
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{desktop::LaunchTarget, skills::v2::SkillV2Body};

    use super::{derive_checks, DerivedCheck, ValidatedToolCall};

    #[test]
    fn derives_checks_from_executed_calls_and_skill_hints() {
        let calls = vec![
            ValidatedToolCall::AppLaunch {
                application: LaunchTarget::Firefox,
            },
            ValidatedToolCall::BrowserNavigate {
                url: "https://example.com/docs".to_owned(),
            },
            ValidatedToolCall::WorkspaceWrite {
                path: "notes.txt".to_owned(),
                content: "hello".to_owned(),
            },
        ];
        let skill = SkillV2Body {
            name: "firefox-basics".to_owned(),
            version: "1.0.0".to_owned(),
            markdown: "## Success criteria\n- url_origin_matches".to_owned(),
        };
        let checks = derive_checks(&calls, &[skill]);
        assert_eq!(checks.len(), 3);
        assert_eq!(
            checks[0],
            DerivedCheck::ActiveWindowReady {
                application: LaunchTarget::Firefox
            }
        );
        assert_eq!(
            checks[1],
            DerivedCheck::UrlMatches {
                url: "https://example.com/docs".to_owned(),
                origin_only: true
            }
        );
        assert_eq!(
            checks[2],
            DerivedCheck::FileExists {
                path: "notes.txt".to_owned()
            }
        );
    }
}
