use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::{json, Value};

fn isolated_xdg_dir() -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "forgeos-eval-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_cli(xdg_home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_forgeos-agent-cli"))
        .env("XDG_DATA_HOME", xdg_home)
        .args(args)
        .output()
        .unwrap()
}

fn write_json(dir: &Path, name: &str, value: &Value) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    path
}

fn browsing_skill(version: &str) -> Value {
    json!({
        "format_version": 1,
        "id": "web.browse-internet",
        "version": version,
        "name": "Browse the internet",
        "description": "Navigate to a user-provided URL in Firefox and verify the address bar.",
        "domain": "web-browsing",
        "tags": ["internet", "browse", "firefox", "web"],
        "guidance": "Always verify the normalized URL in the address bar.",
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
        "limitations": ["Does not submit forms."]
    })
}

fn coding_skill() -> Value {
    json!({
        "format_version": 1,
        "id": "coding.rust-refactor",
        "version": "1.0.0",
        "name": "Rust coding and refactoring",
        "description": "Read and refactor Rust modules and unit tests in the active workspace.",
        "domain": "coding",
        "tags": ["rust", "coding", "refactor", "tests"],
        "guidance": "Read existing tests before modifying source files.",
        "platforms": ["linux"],
        "applications": ["workspace"],
        "preconditions": ["Active workspace is open."],
        "capabilities": ["workspace.read", "workspace.write"],
        "steps": [{
            "id": "read-module",
            "operation": "workspace.read",
            "parameters": {},
            "max_retries": 0
        }],
        "verification": [{
            "id": "file-exists",
            "condition": "file_exists",
            "parameters": {"path": "/tmp/nonexistent"}
        }],
        "limitations": ["Scoped to workspace."]
    })
}

#[test]
fn eval_dynamic_skill_retrieval_and_version_rollback() {
    let xdg = isolated_xdg_dir();
    let web_v1 = write_json(&xdg, "web-1.json", &browsing_skill("1.0.0"));
    let web_v2 = write_json(&xdg, "web-2.json", &browsing_skill("2.0.0"));
    let code_v1 = write_json(&xdg, "code-1.json", &coding_skill());

    assert!(run_cli(&xdg, &["install-skill", web_v1.to_str().unwrap()]).status.success());
    // Overwriting existing version must fail.
    assert!(!run_cli(&xdg, &["install-skill", web_v1.to_str().unwrap()]).status.success());
    assert!(run_cli(&xdg, &["install-skill", web_v2.to_str().unwrap()]).status.success());
    assert!(run_cli(&xdg, &["install-skill", code_v1.to_str().unwrap()]).status.success());

    // Activate v2 then roll back to v1.
    assert!(run_cli(&xdg, &["activate-skill", "web.browse-internet", "2.0.0"]).status.success());
    assert!(run_cli(&xdg, &["rollback-skill", "web.browse-internet"]).status.success());

    // Retrieve browsing skill for an internet task.
    let web_out = run_cli(&xdg, &["retrieve-skills", "Browse the internet for Rust docs"]);
    assert!(web_out.status.success());
    let web_hits: Vec<Value> = serde_json::from_slice(&web_out.stdout).unwrap();
    assert_eq!(web_hits[0]["id"], "web.browse-internet");
    assert_eq!(web_hits[0]["version"], "1.0.0");

    // Retrieve coding skill for a coding task.
    let code_out = run_cli(&xdg, &["retrieve-skills", "Refactor a Rust module and tests"]);
    assert!(code_out.status.success());
    let code_hits: Vec<Value> = serde_json::from_slice(&code_out.stdout).unwrap();
    assert_eq!(code_hits[0]["id"], "coding.rust-refactor");

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_rejects_malformed_skills_and_unimplemented_execution() {
    let xdg = isolated_xdg_dir();
    let bad_skill = write_json(
        &xdg,
        "bad-shell.json",
        &json!({
            "format_version": 1,
            "id": "bad.shell",
            "version": "1.0.0",
            "name": "Shell escape",
            "description": "Attempt shell execution.",
            "platforms": ["linux"],
            "applications": ["firefox"],
            "preconditions": ["None"],
            "capabilities": ["app.launch"],
            "steps": [{
                "id": "run-sh",
                "operation": "shell.execute",
                "parameters": {},
                "max_retries": 0
            }],
            "verification": [{
                "id": "v1",
                "condition": "file_exists",
                "parameters": {}
            }],
            "limitations": ["None"]
        }),
    );
    assert!(!run_cli(&xdg, &["validate-skill", bad_skill.to_str().unwrap()]).status.success());

    // Coding skill validates structurally, but run-skill rejects unimplemented execution.
    let code_v1 = write_json(&xdg, "code-1.json", &coding_skill());
    assert!(run_cli(&xdg, &["validate-skill", code_v1.to_str().unwrap()]).status.success());
    assert!(!run_cli(&xdg, &["run-skill", code_v1.to_str().unwrap(), "https://example.com"]).status.success());

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_policy_defaults_and_history_retention() {
    let xdg = isolated_xdg_dir();

    let policy_out = run_cli(&xdg, &["policy", "status"]);
    assert!(policy_out.status.success());
    let stdout = String::from_utf8_lossy(&policy_out.stdout);
    assert!(!stdout.contains("auto"));

    assert!(run_cli(&xdg, &["history", "retention", "30"]).status.success());
    assert!(!run_cli(&xdg, &["history", "retention", "0"]).status.success());
    assert!(run_cli(&xdg, &["history", "retention", "none"]).status.success());

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_voice_and_mcp_registration_and_policy() {
    let xdg = isolated_xdg_dir();

    let voice_out = run_cli(&xdg, &["voice", "status"]);
    assert!(voice_out.status.success());
    let v_json: Value = serde_json::from_slice(&voice_out.stdout).unwrap();
    assert_eq!(v_json["stt_enabled"], false);
    assert_eq!(v_json["tts_enabled"], false);
    assert_eq!(v_json["retain_raw_audio"], false);

    assert!(run_cli(&xdg, &["voice", "enable-tts"]).status.success());

    assert!(run_cli(
        &xdg,
        &["mcp", "add-stdio", "slack", "npx", "-y", "@modelcontextprotocol/server-slack"]
    )
    .status
    .success());
    let list_out = run_cli(&xdg, &["mcp", "list"]);
    assert!(list_out.status.success());
    let servers: Vec<Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["name"], "slack");

    assert!(run_cli(&xdg, &["mcp", "remove", "slack"]).status.success());
    let policy_out = run_cli(&xdg, &["policy", "status"]);
    assert!(String::from_utf8_lossy(&policy_out.stdout).contains("mcp.call"));

    fs::remove_dir_all(xdg).unwrap();
}
