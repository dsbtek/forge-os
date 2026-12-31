use std::{fs, net::IpAddr, path::Path, time::Duration};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use tokio::{process::Command, time::timeout};

const MAX_SHELL_OUTPUT_BYTES: usize = 32 * 1024;
const MAX_FETCH_BODY_BYTES: usize = 64 * 1024;
const MAX_FETCH_TEXT_CHARS: usize = 16 * 1024;
const MAX_OS_COMMAND_BYTES: usize = 1024;
const MAX_SHELL_TIMEOUT_SECS: u64 = 60;
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Validate a general OS command prior to mandatory fresh user approval (`RiskLevel::High`).
/// Blocks NUL bytes, oversized strings, invalid working directories, and obvious catastrophic
/// disk/system-wiping footguns before execution.
pub fn validate_os_command(command: &str, working_dir: Option<&str>) -> Result<()> {
    let trimmed = command.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_OS_COMMAND_BYTES || trimmed.contains('\0') {
        bail!("shell.run command must be 1 to {MAX_OS_COMMAND_BYTES} bytes with no NUL characters");
    }
    let normalized = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let blocked_patterns = [
        "rm -rf /",
        "rm -rf /*",
        "rm -fr /",
        "rm -fr /*",
        ":(){:|:&};:",
        "mkfs.",
        "dd of=/dev/sd",
        "dd of=/dev/nvme",
        "chmod -r 777 /",
    ];
    for pat in blocked_patterns {
        if normalized == pat
            || normalized.contains(&format!("{pat} "))
            || normalized.ends_with(pat)
            || (pat.ends_with('.') && normalized.contains(pat))
            || (pat.contains("/dev/") && normalized.contains(pat))
            || (pat == ":(){:|:&};:" && trimmed.replace(' ', "").contains(":(){:|:&};:"))
        {
            bail!("Blocked catastrophic OS command pattern '{pat}'");
        }
    }
    if let Some(dir) = working_dir {
        if dir.is_empty() || dir.len() > 512 || dir.contains('\0') {
            bail!("shell.run working_dir must be a valid non-empty path");
        }
        let p = Path::new(dir);
        if !p.is_dir() {
            bail!("shell.run working_dir '{dir}' does not exist or is not a directory");
        }
    }
    Ok(())
}

/// Execute an approval-gated general OS command via `/bin/sh -c` with timeout, env hygiene,
/// and bounded output. Always requires fresh per-action user confirmation (`RiskLevel::High`).
pub async fn run_os_command(
    command: &str,
    working_dir: Option<&str>,
    timeout_secs: u64,
) -> Result<String> {
    validate_os_command(command, working_dir)?;
    let clamped_timeout = timeout_secs.clamp(1, MAX_SHELL_TIMEOUT_SECS);
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", command.trim()])
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .stdin(std::process::Stdio::null());
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }

    let output = timeout(Duration::from_secs(clamped_timeout), cmd.output())
        .await
        .with_context(|| format!("OS command timed out after {clamped_timeout}s"))?
        .context("Could not execute OS command via /bin/sh")?;

    let mut combined = String::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    combined.push_str(&format!(
        "exit_code: {}\n",
        output.status.code().unwrap_or(-1)
    ));
    if !stdout.is_empty() {
        combined.push_str("stdout:\n");
        combined.push_str(&stdout);
    }
    if !stderr.is_empty() {
        combined.push_str("\nstderr:\n");
        combined.push_str(&stderr);
    }
    if combined.len() > MAX_SHELL_OUTPUT_BYTES {
        combined.truncate(MAX_SHELL_OUTPUT_BYTES);
        combined.push_str("\n[truncated]");
    }
    Ok(combined)
}

/// Validate an allow-listed sandboxed command profile (legacy read-only helper).
#[allow(dead_code)]
pub fn validate_shell_command(program: &str, args: &[String]) -> Result<()> {
    if args.len() > 16 {
        bail!("shell.run accepts at most 16 arguments");
    }
    for arg in args {
        if arg.len() > 256 || arg.contains('\0') {
            bail!("shell.run argument exceeds 256 bytes or contains a null byte");
        }
    }
    match program {
        "ls" | "pwd" | "uname" | "wc" => Ok(()),
        "git" => {
            let sub = args
                .first()
                .map(String::as_str)
                .context("git requires a read-only subcommand (status, diff, log, branch, show)")?;
            if !matches!(sub, "status" | "diff" | "log" | "branch" | "show") {
                bail!("shell.run only permits read-only git subcommands (status, diff, log, branch, show)");
            }
            Ok(())
        }
        "cargo" => {
            let sub = args
                .first()
                .map(String::as_str)
                .context("cargo requires a subcommand (check, test, metadata)")?;
            if !matches!(sub, "check" | "test" | "metadata") {
                bail!("shell.run only permits cargo check, test, or metadata");
            }
            Ok(())
        }
        other => bail!(
            "Program '{other}' is not in the sandboxed shell.run allow-list (ls, pwd, uname, wc, git, cargo)"
        ),
    }
}

#[allow(dead_code)]
pub async fn run_sandboxed_shell(
    program: &str,
    args: &[String],
    timeout_secs: u64,
) -> Result<String> {
    validate_shell_command(program, args)?;
    let clamped_timeout = timeout_secs.clamp(1, MAX_SHELL_TIMEOUT_SECS);
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_remove("API_KEY").env_remove("GEMINI_API_KEY")
        .stdin(std::process::Stdio::null());

    let output = timeout(Duration::from_secs(clamped_timeout), cmd.output())
        .await
        .with_context(|| format!("shell.run '{program}' timed out after {clamped_timeout}s"))?
        .with_context(|| format!("Could not execute '{program}'"))?;

    let mut combined = String::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    combined.push_str(&format!(
        "exit_code: {}\n",
        output.status.code().unwrap_or(-1)
    ));
    if !stdout.is_empty() {
        combined.push_str("stdout:\n");
        combined.push_str(&stdout);
    }
    if !stderr.is_empty() {
        combined.push_str("\nstderr:\n");
        combined.push_str(&stderr);
    }
    if combined.len() > MAX_SHELL_OUTPUT_BYTES {
        combined.truncate(MAX_SHELL_OUTPUT_BYTES);
        combined.push_str("\n[truncated]");
    }
    Ok(combined)
}

/// Move a regular file inside the current workspace without symlink escape or silent overwrite.
pub fn move_workspace_file(source: &str, destination: &str, dry_run: bool) -> Result<String> {
    move_workspace_file_in(Path::new("."), source, destination, dry_run)
}

pub fn move_workspace_file_in(
    root: &Path,
    source: &str,
    destination: &str,
    dry_run: bool,
) -> Result<String> {
    validate_workspace_rel_path(source)?;
    validate_workspace_rel_path(destination)?;
    if source == destination {
        bail!("Source and destination paths must differ");
    }

    let src_path = root.join(source);
    let dst_path = root.join(destination);

    let src_meta = fs::symlink_metadata(&src_path)
        .with_context(|| format!("Source file '{source}' not found"))?;
    if src_meta.file_type().is_symlink() || !src_meta.is_file() {
        bail!("fs.move source '{source}' must be a regular file, not a symlink or directory");
    }
    if fs::symlink_metadata(&dst_path).is_ok() {
        bail!("fs.move refuses to overwrite existing destination '{destination}'");
    }

    if dry_run {
        return Ok(format!(
            "DRY_RUN: would move regular file '{source}' ({} bytes) to '{destination}'",
            src_meta.len()
        ));
    }

    if let Some(parent) = dst_path.parent() {
        if parent != root && !parent.exists() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not create destination directory for '{destination}'"))?;
        }
    }
    fs::rename(&src_path, &dst_path)
        .with_context(|| format!("Could not move '{source}' to '{destination}'"))?;
    Ok(format!("Moved '{source}' to '{destination}'."))
}

fn validate_workspace_rel_path(path: &str) -> Result<()> {
    if path.is_empty() || path.len() > 256 || path.starts_with('/') || path.starts_with('\\') || path.contains('\0') {
        bail!("Workspace path '{path}' must be a valid relative path");
    }
    if path.split(['/', '\\']).any(|seg| seg == ".." || seg.is_empty()) {
        bail!("Workspace path '{path}' must not traverse parent directories");
    }
    Ok(())
}

/// Read-only HTTP(S) GET fetch with no redirects, no private headers, and readable HTML extraction.
pub async fn fetch_readonly_url(raw_url: &str) -> Result<String> {
    let parsed = validate_fetch_url(raw_url)?;
    let client = Client::builder()
        .timeout(FETCH_TIMEOUT)
        .user_agent("ForgeOS/0.1 (local-first agent)")
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Could not initialize read-only HTTP client")?;
    let resp = client
        .get(parsed.clone())
        .send()
        .await
        .with_context(|| format!("Could not fetch URL '{}'", parsed.host_str().unwrap_or("")))?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = resp.bytes().await.context("Could not read response body")?;
    let truncated = bytes.len() > MAX_FETCH_BODY_BYTES;
    let slice = &bytes[..bytes.len().min(MAX_FETCH_BODY_BYTES)];
    let raw_body = String::from_utf8_lossy(slice);
    let cleaned = if content_type.contains("html") || raw_body.trim_start().starts_with('<') {
        extract_readable_text(&raw_body)
    } else {
        raw_body.into_owned()
    };
    let final_body: String = cleaned.chars().take(MAX_FETCH_TEXT_CHARS).collect();
    Ok(format!(
        "UNTRUSTED_WEB_CONTENT (status={}, truncated={truncated}):\n{final_body}",
        status.as_u16()
    ))
}

/// Strip `<script>`, `<style>`, `<noscript>`, and HTML tags into concise readable text
/// for local LLM consumption.
pub fn extract_readable_text(html: &str) -> String {
    let mut stripped = html.to_owned();
    for tag in ["script", "style", "noscript", "svg"] {
        loop {
            let lower = stripped.to_ascii_lowercase();
            let open_pat = format!("<{tag}");
            let close_pat = format!("</{tag}>");
            let Some(start) = lower.find(&open_pat) else {
                break;
            };
            let end = lower[start..]
                .find(&close_pat)
                .map(|rel| start + rel + close_pat.len())
                .unwrap_or(stripped.len());
            stripped.replace_range(start..end, " ");
        }
    }

    let mut out = String::with_capacity(stripped.len().min(MAX_FETCH_TEXT_CHARS));
    let mut in_tag = false;
    for ch in stripped.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Public read-only web search using DuckDuckGo Lite (zero API key) or optional
/// `FORGEOS_SEARCH_URL` override (e.g. local SearXNG). Output is tagged UNTRUSTED_WEB_CONTENT.
pub async fn web_search(query: &str, max_results: usize) -> Result<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        bail!("web.search query must be between 1 and 256 bytes");
    }
    let limit = max_results.clamp(1, 8);
    let base = std::env::var("FORGEOS_SEARCH_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://lite.duckduckgo.com/lite/".to_owned());
    let mut url = validate_fetch_url(&base)?;
    url.query_pairs_mut().append_pair("q", trimmed);

    let client = Client::builder()
        .timeout(FETCH_TIMEOUT)
        .user_agent("ForgeOS/0.1 (local-first agent)")
        .redirect(reqwest::redirect::Policy::limited(2))
        .build()
        .context("Could not initialize web.search HTTP client")?;
    let resp = client
        .get(url)
        .send()
        .await
        .context("Could not reach web search endpoint")?;
    if !resp.status().is_success() {
        bail!("web.search returned HTTP {}", resp.status().as_u16());
    }
    let bytes = resp.bytes().await.context("Could not read search response")?;
    let slice = &bytes[..bytes.len().min(MAX_FETCH_BODY_BYTES * 2)];
    let html = String::from_utf8_lossy(slice);
    let results = parse_ddg_lite_results(&html, limit);
    if results.is_empty() {
        let fallback = extract_readable_text(&html);
        let snippet: String = fallback.chars().take(2000).collect();
        return Ok(format!(
            "UNTRUSTED_WEB_CONTENT (web.search query=\"{trimmed}\", results=0):\n{snippet}"
        ));
    }
    let mut lines = vec![format!(
        "UNTRUSTED_WEB_CONTENT (web.search query=\"{trimmed}\", results={}):",
        results.len()
    )];
    for (idx, (title, href, snippet)) in results.into_iter().enumerate() {
        lines.push(format!("{}. {} — {}", idx + 1, title, href));
        if !snippet.is_empty() {
            lines.push(format!("   {}", snippet));
        }
    }
    Ok(lines.join("\n"))
}

pub fn parse_ddg_lite_results(html: &str, limit: usize) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    let mut cursor = 0usize;
    let marker = "class='result-link'";
    let marker_dq = "class=\"result-link\"";
    while results.len() < limit {
        let rest = &html[cursor..];
        let pos = match (rest.find(marker), rest.find(marker_dq)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(rel) = pos else {
            break;
        };
        let abs = cursor + rel;
        let tag_start = html[..abs].rfind('<').unwrap_or(abs);
        let Some(tag_end_rel) = html[abs..].find('>') else {
            break;
        };
        let tag_end = abs + tag_end_rel;
        let tag_str = &html[tag_start..=tag_end];
        let href = extract_attr(tag_str, "href").unwrap_or_default();
        let Some(close_a_rel) = html[tag_end..].find("</a>") else {
            break;
        };
        let title_raw = &html[tag_end + 1..tag_end + close_a_rel];
        let title = extract_readable_text(title_raw);
        cursor = tag_end + close_a_rel + 4;

        // Look ahead briefly for a result-snippet cell
        let lookahead = &html[cursor..html.len().min(cursor + 1200)];
        let snippet = lookahead
            .find("result-snippet")
            .and_then(|s_idx| {
                let after = &lookahead[s_idx..];
                let open_end = after.find('>')?;
                let close = after[open_end..].find("</td>")?;
                Some(extract_readable_text(&after[open_end + 1..open_end + close]))
            })
            .unwrap_or_default();

        if !title.is_empty() && !href.is_empty() {
            results.push((title, href, snippet));
        }
    }
    results
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{name}={quote}");
        if let Some(start) = tag.find(&pat) {
            let val_start = start + pat.len();
            if let Some(end) = tag[val_start..].find(quote) {
                return Some(tag[val_start..val_start + end].to_owned());
            }
        }
    }
    None
}

pub fn validate_fetch_url(raw_url: &str) -> Result<Url> {
    let url = Url::parse(raw_url).context("net.fetch requires an absolute URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("net.fetch URL must be HTTP(S) with a host and no embedded credentials");
    }
    let host = url.host_str().unwrap_or_default();
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || matches!(host.parse::<IpAddr>(), Ok(ip) if ip.is_loopback());
    if url.scheme() == "http" && !is_loopback {
        bail!("net.fetch requires HTTPS for non-loopback hosts");
    }
    Ok(url)
}

/// Explicit cross-platform capability compatibility matrix (Phase 7).
pub fn platform_compatibility_matrix() -> Value {
    json!({
        "current_os": std::env::consts::OS,
        "platforms": [
            {
                "os": "linux",
                "status": "supported_primary",
                "accessibility_api": "AT-SPI2",
                "apps": ["firefox", "libreoffice-writer"],
                "surfaces": {
                    "app_launch_and_attach": "supported",
                    "ui_snapshot_and_semantic_actions": "supported (AT-SPI2)",
                    "ui_key_and_scroll": "x11_via_xdotool (restricted on Wayland)",
                    "ui_screenshot": "opt_in_via_gnome_screenshot",
                    "sandboxed_shell": "supported (allow-listed profiles, disabled by default)",
                    "workspace_fs": "supported (scoped, disabled by default)",
                    "readonly_net_fetch": "supported (HTTPS only, disabled by default)",
                    "mcp_tools": "supported (stdio and HTTP(S))"
                }
            },
            {
                "os": "windows",
                "status": "planned",
                "accessibility_api": "UI Automation (UIA)",
                "surfaces": {
                    "desktop_adapter": "not_yet_implemented",
                    "sandboxed_shell": "supported_cross_platform",
                    "mcp_tools": "supported_cross_platform"
                }
            },
            {
                "os": "macos",
                "status": "planned",
                "accessibility_api": "AXUIElement (Accessibility API)",
                "surfaces": {
                    "desktop_adapter": "not_yet_implemented",
                    "sandboxed_shell": "supported_cross_platform",
                    "mcp_tools": "supported_cross_platform"
                }
            }
        ]
    })
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{
        extract_readable_text, move_workspace_file_in, parse_ddg_lite_results, run_os_command,
        run_sandboxed_shell, validate_fetch_url, validate_os_command, validate_shell_command,
    };

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-surf-test-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn shell_allowlist_blocks_arbitrary_shells_and_write_git_commands() {
        assert!(validate_shell_command("ls", &["-la".to_owned()]).is_ok());
        assert!(validate_shell_command("git", &["status".to_owned()]).is_ok());
        assert!(validate_shell_command("git", &["push".to_owned()]).is_err());
        assert!(validate_shell_command("sh", &["-c".to_owned(), "echo hi".to_owned()]).is_err());
        assert!(validate_shell_command("rm", &["-rf".to_owned(), "/".to_owned()]).is_err());
    }

    #[tokio::test]
    async fn sandboxed_shell_executes_pwd_cleanly() {
        let out = run_sandboxed_shell("pwd", &[], 5).await.unwrap();
        assert!(out.contains("exit_code: 0"));
    }

    #[test]
    fn workspace_move_supports_dry_run_and_refuses_overwrite_or_traversal() {
        let root = temp_dir();
        fs::write(root.join("a.txt"), "hello").unwrap();
        fs::write(root.join("existing.txt"), "keep").unwrap();

        // Dry run does not move file
        let dry = move_workspace_file_in(&root, "a.txt", "b.txt", true).unwrap();
        assert!(dry.contains("DRY_RUN"));
        assert!(root.join("a.txt").exists());
        assert!(!root.join("b.txt").exists());

        // Refuses overwrite & traversal
        assert!(move_workspace_file_in(&root, "a.txt", "existing.txt", false).is_err());
        assert!(move_workspace_file_in(&root, "a.txt", "../escape.txt", false).is_err());

        // Real move succeeds
        move_workspace_file_in(&root, "a.txt", "sub/b.txt", false).unwrap();
        assert!(!root.join("a.txt").exists());
        assert_eq!(fs::read_to_string(root.join("sub/b.txt")).unwrap(), "hello");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn net_fetch_requires_https_for_remote_and_rejects_credentials() {
        assert!(validate_fetch_url("https://example.com/docs").is_ok());
        assert!(validate_fetch_url("http://127.0.0.1:8080/health").is_ok());
        assert!(validate_fetch_url("http://example.com/insecure").is_err());
        assert!(validate_fetch_url("https://user:pass@example.com").is_err());
    }

    #[tokio::test]
    async fn os_command_blocks_catastrophic_patterns_and_executes_valid_commands() {
        assert!(validate_os_command("rm -rf /", None).is_err());
        assert!(validate_os_command("mkfs.ext4 /dev/sda1", None).is_err());
        assert!(validate_os_command(":(){:|:&};:", None).is_err());
        assert!(validate_os_command("echo forgeos-ok", None).is_ok());

        let out = run_os_command("echo forgeos-ok", None, 5).await.unwrap();
        assert!(out.contains("exit_code: 0"));
        assert!(out.contains("forgeos-ok"));
    }

    #[test]
    fn extracts_readable_text_and_parses_ddg_lite_results() {
        let html = "<html><head><style>body{color:red}</style><script>alert(1)</script></head><body><h1>Guide</h1><p>Use &amp; enjoy.</p></body></html>";
        let text = extract_readable_text(html);
        assert_eq!(text, "Guide Use & enjoy.");

        let ddg = r#"<table><tr><td><a rel="nofollow" href="https://example.com/a" class="result-link">Example Guide</a></td></tr><tr><td class="result-snippet">Step by step tutorial.</td></tr></table>"#;
        let parsed = parse_ddg_lite_results(ddg, 5);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "Example Guide");
        assert_eq!(parsed[0].1, "https://example.com/a");
        assert_eq!(parsed[0].2, "Step by step tutorial.");
    }
}
