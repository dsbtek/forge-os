pub mod input;

use std::{collections::HashMap, path::PathBuf};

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

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, ValueEnum)]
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
    activate_button, attach_app, capture_target_window_screenshot, click_element, focus_element,
    launch, navigate, observe, press_key_chord, record_teaching, scroll_active_window,
    select_element_option, snapshot_active_window, type_into_element, type_text,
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

#[cfg(not(target_os = "linux"))]
pub async fn attach_app(_target: LaunchTarget) -> Result<String> {
    bail!("Application attach is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn snapshot_active_window(
    _target: LaunchTarget,
    _snapshot_id: u64,
) -> Result<(UiSnapshot, HashMap<String, ElementRefTarget>)> {
    bail!("UI snapshot is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn click_element(_target: LaunchTarget, _entry: &ElementRefTarget) -> Result<()> {
    bail!("Generic UI click is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn type_into_element(
    _target: LaunchTarget,
    _entry: &ElementRefTarget,
    _text: &str,
) -> Result<()> {
    bail!("Generic UI text entry is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn focus_element(_target: LaunchTarget, _entry: &ElementRefTarget) -> Result<()> {
    bail!("Generic UI focus is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn select_element_option(
    _target: LaunchTarget,
    _entry: &ElementRefTarget,
    _option: &str,
) -> Result<()> {
    bail!("Generic UI select is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn scroll_active_window(
    _target: LaunchTarget,
    _direction: ScrollDirection,
    _amount: u8,
) -> Result<()> {
    bail!("UI scroll is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn press_key_chord(_target: LaunchTarget, _key: &str) -> Result<()> {
    bail!("UI key chord is currently supported only on Linux")
}

#[cfg(not(target_os = "linux"))]
pub async fn capture_target_window_screenshot(_target: LaunchTarget) -> Result<ScreenshotCapture> {
    bail!("Target-window screenshot capture is currently supported only on Linux")
}

// --- Phase 3: Generic desktop control types ---

#[derive(Clone, Debug, serde::Serialize)]
pub struct SnapshotNode {
    pub element_ref: String,
    pub depth: usize,
    pub role: String,
    pub name: String,
    pub enabled: bool,
    pub editable: bool,
    pub focusable: bool,
    pub actions: Vec<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct UiSnapshot {
    pub snapshot_id: u64,
    pub application: &'static str,
    pub window_title: String,
    pub truncated: bool,
    pub nodes: Vec<SnapshotNode>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElementRefTarget {
    pub snapshot_id: u64,
    pub application: LaunchTarget,
    pub bus_name: String,
    pub object_path: String,
    pub role: String,
}

/// Session-scoped registry mapping opaque element references (`s1:e4`) to live AT-SPI targets.
/// Automatically invalidates older snapshots per application so stale references are refused.
#[derive(Default)]
pub struct SnapshotRegistry {
    next_id: u64,
    latest_by_app: HashMap<LaunchTarget, (u64, HashMap<String, ElementRefTarget>)>,
}

impl SnapshotRegistry {
    pub fn allocate_snapshot_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn register(
        &mut self,
        target: LaunchTarget,
        snapshot_id: u64,
        entries: HashMap<String, ElementRefTarget>,
    ) {
        self.latest_by_app.insert(target, (snapshot_id, entries));
    }

    pub fn resolve(&self, target: LaunchTarget, element_ref: &str) -> Result<&ElementRefTarget> {
        validate_element_ref(element_ref)?;
        let Some((latest_id, map)) = self.latest_by_app.get(&target) else {
            bail!(
                "No active UI snapshot for {}; call ui.snapshot before targeting '{element_ref}'",
                target.display_name()
            );
        };
        let Some(entry) = map.get(element_ref) else {
            bail!(
                "Element reference '{element_ref}' is unknown or stale for {} (latest snapshot s{latest_id}); take a fresh ui.snapshot",
                target.display_name()
            );
        };
        if entry.snapshot_id != *latest_id || entry.application != target {
            bail!("Element reference '{element_ref}' does not belong to the latest snapshot");
        }
        Ok(entry)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct ScreenshotCapture {
    pub application: &'static str,
    pub mime_type: &'static str,
    pub bytes_len: usize,
    pub path: PathBuf,
    pub note: &'static str,
}

pub fn validate_element_ref(raw: &str) -> Result<()> {
    let valid = raw.len() >= 4
        && raw.len() <= 32
        && raw.starts_with('s')
        && raw
            .split_once(":e")
            .is_some_and(|(s, e)| {
                !s[1..].is_empty()
                    && s[1..].bytes().all(|b| b.is_ascii_digit())
                    && !e.is_empty()
                    && e.bytes().all(|b| b.is_ascii_digit())
            });
    if !valid {
        bail!("Invalid element_ref '{raw}' (expected opaque snapshot reference like 's1:e4')");
    }
    Ok(())
}

const ALLOWED_KEY_CHORDS: &[&str] = &[
    "Return",
    "Escape",
    "Tab",
    "BackSpace",
    "Delete",
    "Up",
    "Down",
    "Left",
    "Right",
    "Home",
    "End",
    "Page_Up",
    "Page_Down",
    "Ctrl+s",
    "Ctrl+a",
    "Ctrl+c",
    "Ctrl+v",
    "Ctrl+z",
    "Ctrl+f",
    "Ctrl+w",
    "Ctrl+l",
];

pub fn validate_key_chord(key: &str) -> Result<()> {
    if !ALLOWED_KEY_CHORDS.contains(&key) {
        bail!("Unsupported or disallowed key chord '{key}'");
    }
    Ok(())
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopSupportTier {
    Tier1,
    Tier2,
    Unsupported,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct DesktopCapabilities {
    pub os: &'static str,
    pub session_type: String,
    pub desktop_environment: String,
    pub tier: DesktopSupportTier,
    pub semantic_accessibility: bool,
    pub synthetic_input_available: bool,
    pub window_screenshot_available: bool,
    pub notes: &'static str,
}

/// Classify a Linux desktop session against Decision D3 (Tier 1 / Tier 2 / Unsupported).
pub fn classify_linux_desktop_session(
    session_type: &str,
    desktop_env: &str,
    has_xdotool: bool,
    has_screenshot_tool: bool,
) -> DesktopCapabilities {
    let session_norm = session_type.trim().to_ascii_lowercase();
    let de_norm = desktop_env.trim().to_ascii_lowercase();
    let is_gnome = de_norm.contains("gnome") || de_norm.contains("ubuntu");
    let is_kde = de_norm.contains("kde") || de_norm.contains("plasma");

    let (tier, synthetic_input_available, notes) = match session_norm.as_str() {
        "wayland" if is_gnome => (
            DesktopSupportTier::Tier1,
            false,
            "Tier 1 (GNOME on Wayland): AT-SPI2 semantic automation supported; synthetic key/scroll fails closed on Wayland.",
        ),
        "x11" if is_gnome || is_kde => (
            DesktopSupportTier::Tier1,
            has_xdotool,
            "Tier 1 (GNOME/KDE on X11): AT-SPI2 semantic automation supported; synthetic key/scroll requires xdotool.",
        ),
        "wayland" if is_kde => (
            DesktopSupportTier::Tier2,
            false,
            "Tier 2 (KDE Plasma on Wayland): AT-SPI2 semantic automation supported; synthetic key/scroll unavailable until portal EIS.",
        ),
        _ => (
            DesktopSupportTier::Unsupported,
            false,
            "Unsupported or headless desktop session: desktop UI primitives fail closed; CLI/workspace/MCP tools remain available.",
        ),
    };

    let semantic_accessibility = tier != DesktopSupportTier::Unsupported;
    DesktopCapabilities {
        os: "linux",
        session_type: if session_norm.is_empty() {
            "unknown".to_owned()
        } else {
            session_norm
        },
        desktop_environment: if de_norm.is_empty() {
            "unknown".to_owned()
        } else {
            de_norm
        },
        tier,
        semantic_accessibility,
        synthetic_input_available,
        window_screenshot_available: semantic_accessibility && has_screenshot_tool,
        notes,
    }
}

/// Probe current host desktop environment and automation capabilities honestly (Decisions D3 & D4).
pub fn detect_desktop_capabilities() -> DesktopCapabilities {
    if std::env::consts::OS != "linux" {
        return DesktopCapabilities {
            os: std::env::consts::OS,
            session_type: "native".to_owned(),
            desktop_environment: std::env::consts::OS.to_owned(),
            tier: DesktopSupportTier::Unsupported,
            semantic_accessibility: false,
            synthetic_input_available: false,
            window_screenshot_available: false,
            notes: "Desktop adapter for this OS is planned for Phase 7 (Windows UIA / macOS AX); desktop UI primitives fail closed.",
        };
    }

    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let desktop_env = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let on_path = |candidates: &[&str]| -> bool {
        let Some(path_var) = std::env::var_os("PATH") else {
            return false;
        };
        candidates.iter().any(|bin| {
            std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
        })
    };
    classify_linux_desktop_session(
        &session_type,
        &desktop_env,
        on_path(&["xdotool"]),
        on_path(&["gnome-screenshot", "spectacle", "grim"]),
    )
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
    use std::collections::HashMap;

    use super::{
        classify_linux_desktop_session, navigation_origin_matches, normalize_navigation_url,
        validate_accessible_button_name, validate_accessible_text_entry_name,
        validate_document_text_match, validate_element_ref, validate_key_chord, validate_ui_text,
        validate_window_title, window_title_matches, DesktopSupportTier, ElementRefTarget,
        LaunchTarget, SnapshotRegistry, MAX_UI_TEXT_BYTES,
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

    #[test]
    fn snapshot_registry_refuses_stale_and_cross_app_element_refs() {
        let mut reg = SnapshotRegistry::default();
        let s1 = reg.allocate_snapshot_id();
        let mut map1 = HashMap::new();
        map1.insert(
            format!("s{s1}:e1"),
            ElementRefTarget {
                snapshot_id: s1,
                application: LaunchTarget::Firefox,
                bus_name: ":1.10".to_owned(),
                object_path: "/org/a11y/atspi/accessible/1".to_owned(),
                role: "PushButton".to_owned(),
            },
        );
        reg.register(LaunchTarget::Firefox, s1, map1);
        assert!(reg.resolve(LaunchTarget::Firefox, "s1:e1").is_ok());
        assert!(reg.resolve(LaunchTarget::Writer, "s1:e1").is_err());

        // New snapshot invalidates s1:e1
        let s2 = reg.allocate_snapshot_id();
        reg.register(LaunchTarget::Firefox, s2, HashMap::new());
        assert!(reg.resolve(LaunchTarget::Firefox, "s1:e1").is_err());
    }

    #[test]
    fn validates_element_refs_and_key_chords() {
        assert!(validate_element_ref("s1:e4").is_ok());
        assert!(validate_element_ref("/org/a11y/path").is_err());
        assert!(validate_element_ref("s1:e").is_err());

        assert!(validate_key_chord("Return").is_ok());
        assert!(validate_key_chord("Ctrl+s").is_ok());
        assert!(validate_key_chord("Alt+F4").is_err());
        assert!(validate_key_chord("Super+l").is_err());
    }

    #[test]
    fn classifies_linux_desktop_tiers_honestly() {
        let gnome_wayland = classify_linux_desktop_session("wayland", "ubuntu:GNOME", true, true);
        assert_eq!(gnome_wayland.tier, DesktopSupportTier::Tier1);
        assert!(gnome_wayland.semantic_accessibility);
        assert!(!gnome_wayland.synthetic_input_available);
        assert!(gnome_wayland.window_screenshot_available);

        let kde_x11 = classify_linux_desktop_session("x11", "KDE", true, false);
        assert_eq!(kde_x11.tier, DesktopSupportTier::Tier1);
        assert!(kde_x11.synthetic_input_available);
        assert!(!kde_x11.window_screenshot_available);

        let kde_wayland = classify_linux_desktop_session("wayland", "KDE", true, true);
        assert_eq!(kde_wayland.tier, DesktopSupportTier::Tier2);
        assert!(!kde_wayland.synthetic_input_available);

        let headless = classify_linux_desktop_session("tty", "", false, false);
        assert_eq!(headless.tier, DesktopSupportTier::Unsupported);
        assert!(!headless.semantic_accessibility);
    }
}
