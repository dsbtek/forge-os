use anyhow::{bail, Context, Result};
use clap::ValueEnum;

pub const MAX_SEMANTIC_EVENTS: usize = 50;
const MAX_NAVIGATION_URL_LENGTH: usize = 2048;
const MAX_ACCESSIBLE_BUTTON_NAME_CHARS: usize = 160;
const MAX_UI_TEXT_BYTES: usize = 4096;
const MAX_DOCUMENT_TEXT_MATCH_CHARS: usize = 512;

pub(crate) fn validate_accessible_button_name(name: &str) -> Result<()> {
    validate_accessible_name(name, "Accessible button")
}

pub(crate) fn validate_accessible_text_entry_name(name: &str) -> Result<()> {
    validate_accessible_name(name, "Accessible text-entry field")
}

pub(crate) fn validate_window_title(title: &str) -> Result<()> {
    validate_accessible_name(title, "Expected window title")
}

pub(crate) fn window_title_matches(actual_title: &str, expected_title: &str) -> bool {
    actual_title == expected_title
}

pub(crate) fn navigation_origin_matches(expected_url: &str, observed_url: &str) -> bool {
    let Ok(expected_url) = normalize_navigation_url(expected_url) else {
        return false;
    };
    let Ok(observed_url) = normalize_navigation_url(observed_url.trim()) else {
        return false;
    };
    let Ok(expected) = reqwest::Url::parse(&expected_url) else {
        return false;
    };
    let Ok(observed) = reqwest::Url::parse(&observed_url) else {
        return false;
    };

    expected.scheme() == observed.scheme()
        && expected.host_str() == observed.host_str()
        && expected.port_or_known_default() == observed.port_or_known_default()
}

fn validate_accessible_name(name: &str, description: &str) -> Result<()> {
    if name.trim().is_empty()
        || name.chars().count() > MAX_ACCESSIBLE_BUTTON_NAME_CHARS
        || name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
    {
        bail!(
            "{description} name must contain 1 to {MAX_ACCESSIBLE_BUTTON_NAME_CHARS} non-control characters"
        );
    }
    Ok(())
}

pub(crate) fn validate_ui_text(text: &str) -> Result<()> {
    if text.is_empty()
        || text.len() > MAX_UI_TEXT_BYTES
        || text.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
    {
        bail!(
            "UI text must contain 1 to {MAX_UI_TEXT_BYTES} UTF-8 bytes and no control or bidirectional formatting characters"
        );
    }
    Ok(())
}

pub(crate) fn validate_document_text_match(text: &str) -> Result<()> {
    validate_ui_text(text)?;
    if text.chars().count() > MAX_DOCUMENT_TEXT_MATCH_CHARS {
        bail!("Expected document text must be at most {MAX_DOCUMENT_TEXT_MATCH_CHARS} characters");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum LaunchTarget {
    Firefox,
    Writer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NavigationVerification {
    Verified,
    Mismatch,
    AddressBarNotFound,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentTextVerification {
    Match,
    Mismatch,
    DocumentTextNotFound,
}

impl LaunchTarget {
    pub const ALL: [Self; 2] = [Self::Firefox, Self::Writer];

    pub fn id(self) -> &'static str {
        match self {
            Self::Firefox => "firefox",
            Self::Writer => "libreoffice-writer",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Firefox => "Firefox",
            Self::Writer => "LibreOffice Writer",
        }
    }
}

pub fn normalize_navigation_url(raw_url: &str) -> Result<String> {
    if raw_url.len() > MAX_NAVIGATION_URL_LENGTH {
        bail!("Navigation URL must be at most {MAX_NAVIGATION_URL_LENGTH} bytes");
    }

    let url = reqwest::Url::parse(raw_url)
        .context("Navigation target must be an absolute HTTP(S) URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("Navigation target must be an HTTP(S) URL without embedded credentials");
    }

    let normalized = url.to_string();
    if normalized.len() > MAX_NAVIGATION_URL_LENGTH {
        bail!("Normalized navigation URL exceeds {MAX_NAVIGATION_URL_LENGTH} bytes");
    }
    Ok(normalized)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ApplicationDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub platform: &'static str,
    pub supported_on_current_os: bool,
}

pub fn discover_applications() -> Vec<ApplicationDescriptor> {
    let linux_supported = cfg!(target_os = "linux");
    LaunchTarget::ALL
        .iter()
        .map(|target| ApplicationDescriptor {
            id: target.id(),
            display_name: target.display_name(),
            platform: "linux",
            supported_on_current_os: linux_supported,
        })
        .collect()
}

/// Narrow, typed interface for desktop application adapters.
/// Adapters never accept raw shell commands or unvalidated model output.
pub trait DesktopAdapter {
    fn launch(&self, target: LaunchTarget) -> Result<u32>;
    fn navigate(&self, url: &str) -> Result<u32>;
}

pub struct PlatformDesktopAdapter;

impl DesktopAdapter for PlatformDesktopAdapter {
    fn launch(&self, target: LaunchTarget) -> Result<u32> {
        launch(target)
    }

    fn navigate(&self, url: &str) -> Result<u32> {
        navigate(url)
    }
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
pub use linux::{
    activate_button, launch, navigate, observe, record_teaching, type_text,
    verify_document_text_contains, verify_navigation, verify_navigation_origin,
    verify_window_title, wait_for_active_window,
};

#[cfg(not(target_os = "linux"))]
pub fn launch(_target: LaunchTarget) -> Result<u32> {
    bail!("Desktop application launching is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub fn navigate(_url: &str) -> Result<u32> {
    bail!("Firefox navigation is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn verify_navigation(_expected_url: &str) -> Result<NavigationVerification> {
    bail!("Firefox accessibility verification is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn verify_navigation_origin(_expected_url: &str) -> Result<NavigationVerification> {
    bail!("Firefox accessibility verification is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn verify_document_text_contains(
    _expected_text: &str,
) -> Result<DocumentTextVerification> {
    bail!("Writer document text verification is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn verify_window_title(_target: LaunchTarget, _expected_title: &str) -> Result<bool> {
    bail!("Window-title verification is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn wait_for_active_window(
    _target: LaunchTarget,
    _max_wait: std::time::Duration,
) -> Result<bool> {
    bail!("Application readiness verification is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn observe(_target: LaunchTarget) -> Result<Observation> {
    bail!("Desktop accessibility observation is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn activate_button(_target: LaunchTarget, _name: &str) -> Result<()> {
    bail!("Accessible button activation is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn type_text(_target: LaunchTarget, _name: &str, _text: &str) -> Result<()> {
    bail!("Accessible text entry is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn record_teaching(_target: LaunchTarget) -> Result<Option<Vec<SemanticEvent>>> {
    bail!("Desktop teaching capture is currently supported only on Linux")
}

#[derive(serde::Serialize)]
pub struct Observation {
    pub application: &'static str,
    pub notice: &'static str,
    pub truncated: bool,
    pub nodes: Vec<ObservedNode>,
}

#[derive(serde::Serialize)]
pub struct ObservedNode {
    pub depth: usize,
    pub role: String,
    pub name: String,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct SemanticEvent {
    pub kind: String,
    pub role: String,
    pub name: Option<String>,
    pub detail: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{
        navigation_origin_matches, normalize_navigation_url, validate_accessible_button_name,
        validate_accessible_text_entry_name, validate_document_text_match, validate_ui_text,
        validate_window_title, window_title_matches, MAX_UI_TEXT_BYTES,
    };

    #[test]
    fn normalizes_http_urls_and_rejects_non_web_or_credential_urls() {
        assert_eq!(
            normalize_navigation_url("HTTPS://Example.COM/path").unwrap(),
            "https://example.com/path"
        );
        assert!(normalize_navigation_url("file:///etc/passwd").is_err());
        assert!(normalize_navigation_url("https://user:secret@example.com").is_err());
        assert!(normalize_navigation_url("https://").is_err());
    }

    #[test]
    fn navigation_origin_matching_ignores_path_but_checks_scheme_host_and_port() {
        assert!(navigation_origin_matches(
            "https://example.com/requested/path?private=value",
            "https://example.com/different/path#fragment"
        ));
        assert!(navigation_origin_matches(
            "https://example.com/path",
            "https://example.com:443/other"
        ));
        assert!(!navigation_origin_matches(
            "https://example.com/path",
            "http://example.com/path"
        ));
        assert!(!navigation_origin_matches(
            "https://example.com/path",
            "https://example.com:444/path"
        ));
        assert!(!navigation_origin_matches(
            "https://example.com/path",
            "https://example.com.attacker.test/path"
        ));
        assert!(!navigation_origin_matches(
            "https://example.com/path",
            "file:///etc/passwd"
        ));
        assert!(!navigation_origin_matches(
            "https://example.com/path",
            "https://user:secret@example.com/path"
        ));
    }

    #[test]
    fn rejects_oversized_navigation_urls() {
        let url = format!("https://example.com/{}", "a".repeat(2048));
        assert!(normalize_navigation_url(&url).is_err());
    }

    #[test]
    fn discovers_allow_listed_applications() {
        let apps = super::discover_applications();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].id, "firefox");
        assert_eq!(apps[1].id, "libreoffice-writer");
    }

    #[test]
    fn accessible_button_names_are_bounded_and_printable() {
        assert!(validate_accessible_button_name("Save").is_ok());
        assert!(validate_accessible_button_name("  ").is_err());
        assert!(validate_accessible_button_name("Save\u{001b}[31m").is_err());
        assert!(validate_accessible_button_name("Save\u{202e}").is_err());
        assert!(validate_accessible_button_name(&"x".repeat(161)).is_err());
    }

    #[test]
    fn accessible_text_names_and_input_text_are_bounded_and_printable() {
        assert!(validate_accessible_text_entry_name("Search").is_ok());
        assert!(validate_accessible_text_entry_name(" ").is_err());
        assert!(validate_accessible_text_entry_name(&"x".repeat(161)).is_err());

        assert!(validate_ui_text("reviewed query").is_ok());
        assert!(validate_ui_text("").is_err());
        assert!(validate_ui_text("line one\nline two").is_err());
        assert!(validate_ui_text("safe\u{202e}text").is_err());
        assert!(validate_ui_text(&"x".repeat(MAX_UI_TEXT_BYTES)).is_ok());
        assert!(validate_ui_text(&"x".repeat(MAX_UI_TEXT_BYTES + 1)).is_err());
    }

    #[test]
    fn document_text_match_is_nonempty_printable_and_bounded() {
        assert!(validate_document_text_match("reviewed phrase").is_ok());
        assert!(validate_document_text_match("").is_err());
        assert!(validate_document_text_match("line one\nline two").is_err());
        assert!(validate_document_text_match("hidden\u{202e}text").is_err());
        assert!(validate_document_text_match(&"x".repeat(513)).is_err());
    }

    #[test]
    fn window_title_validation_and_matching_are_exact_and_bounded() {
        assert!(validate_window_title("Document - Writer").is_ok());
        assert!(validate_window_title(" ").is_err());
        assert!(validate_window_title("Document\nWriter").is_err());
        assert!(validate_window_title("Document\u{202e}Writer").is_err());
        assert!(validate_window_title(&"x".repeat(161)).is_err());

        assert!(window_title_matches(
            "Document - Writer",
            "Document - Writer"
        ));
        assert!(!window_title_matches("Document - Writer", "Writer"));
    }
}
