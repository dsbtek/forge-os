use std::{fs, net::IpAddr, path::Path, time::Duration};

use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use tokio::{process::Command, time::timeout};

const MAX_SHELL_OUTPUT_BYTES: usize = 32 * 1024;
const MAX_FETCH_BODY_BYTES: usize = 32 * 1024;
const MAX_SHELL_TIMEOUT_SECS: u64 = 30;
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Validate an allow-listed sandboxed command profile (no shell interpreter, no pipes).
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

pub async fn run_sandboxed_shell(
    program: &str,
    args: &[String],
    timeout_secs: u64,
) -> Result<String> {
    validate_shell_command(program, args)?;
    let clamped_timeout = timeout_secs.clamp(1, MAX_SHELL_TIMEOUT_SECS);
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_remove("API_KEY")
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

/// Read-only HTTP(S) GET fetch with no redirects, no private headers, and 32 KiB body cap.
pub async fn fetch_readonly_url(raw_url: &str) -> Result<String> {
    let parsed = validate_fetch_url(raw_url)?;
    let client = Client::builder()
        .timeout(FETCH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Could not initialize read-only HTTP client")?;
    let resp = client
        .get(parsed.clone())
        .send()
        .await
        .with_context(|| format!("Could not fetch URL '{}'", parsed.host_str().unwrap_or("")))?;
    let status = resp.status();
    let bytes = resp.bytes().await.context("Could not read response body")?;
    let truncated = bytes.len() > MAX_FETCH_BODY_BYTES;
    let slice = &bytes[..bytes.len().min(MAX_FETCH_BODY_BYTES)];
    let body = String::from_utf8_lossy(slice);
    Ok(format!(
        "UNTRUSTED_WEB_CONTENT (status={}, truncated={truncated}):\n{body}",
        status.as_u16()
    ))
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
        move_workspace_file_in, run_sandboxed_shell, validate_fetch_url, validate_shell_command,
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
}
