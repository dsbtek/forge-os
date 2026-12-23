use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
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

fn run_cli_in_workspace(xdg_home: &Path, workspace: &Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_forgeos-agent-cli"))
        .env("XDG_DATA_HOME", xdg_home)
        .current_dir(workspace)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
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
            "parameters": {"path": "src/main.rs"},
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

    assert!(run_cli(&xdg, &["install-skill", web_v1.to_str().unwrap()])
        .status
        .success());
    // Overwriting existing version must fail.
    assert!(!run_cli(&xdg, &["install-skill", web_v1.to_str().unwrap()])
        .status
        .success());
    assert!(run_cli(&xdg, &["install-skill", web_v2.to_str().unwrap()])
        .status
        .success());
    assert!(run_cli(&xdg, &["install-skill", code_v1.to_str().unwrap()])
        .status
        .success());

    // Activate v2 then roll back to v1.
    assert!(
        run_cli(&xdg, &["activate-skill", "web.browse-internet", "2.0.0"])
            .status
            .success()
    );
    assert!(run_cli(&xdg, &["rollback-skill", "web.browse-internet"])
        .status
        .success());

    // Retrieve browsing skill for an internet task.
    let web_out = run_cli(
        &xdg,
        &[
            "retrieve-skills",
            "Browse the internet for a public website",
        ],
    );
    assert!(web_out.status.success());
    let web_hits: Vec<Value> = serde_json::from_slice(&web_out.stdout).unwrap();
    assert_eq!(web_hits[0]["id"], "web.browse-internet");
    assert_eq!(web_hits[0]["version"], "1.0.0");

    // Retrieve coding skill for a coding task.
    let code_out = run_cli(
        &xdg,
        &["retrieve-skills", "Refactor a Rust module and tests"],
    );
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
    assert!(
        !run_cli(&xdg, &["validate-skill", bad_skill.to_str().unwrap()])
            .status
            .success()
    );

    // Coding skill validates structurally; workspace writes are still unsupported.
    let code_v1 = write_json(&xdg, "code-1.json", &coding_skill());
    assert!(
        run_cli(&xdg, &["validate-skill", code_v1.to_str().unwrap()])
            .status
            .success()
    );
    let mut write_skill = coding_skill();
    write_skill["steps"][0]["operation"] = json!("workspace.write");
    write_skill["steps"][0]["parameters"] = json!({});
    let write_path = write_json(&xdg, "write-1.json", &write_skill);
    assert!(!run_cli(&xdg, &["run-skill", write_path.to_str().unwrap()])
        .status
        .success());

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_workspace_read_is_policy_gated_bounded_and_json_escaped() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(
        workspace.join("notes.txt"),
        "first line\n\u{001b}[31mred\u{001b}[0m",
    )
    .unwrap();

    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"workspace.read":"auto"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let manifest = json!({
        "format_version": 1,
        "id": "workspace.read-notes",
        "version": "1.0.0",
        "name": "Read workspace notes",
        "description": "Read a bounded UTF-8 text file.",
        "platforms": ["linux"],
        "applications": [],
        "preconditions": ["The requested file is in the workspace."],
        "capabilities": ["workspace.read"],
        "steps": [{
            "id": "read-notes",
            "operation": "workspace.read",
            "parameters": {"path": "notes.txt"},
            "max_retries": 0
        }],
        "verification": [{
            "id": "notes-exist",
            "condition": "file_exists",
            "parameters": {"path": workspace.join("notes.txt").to_str().unwrap()}
        }],
        "limitations": ["Read-only and limited to the active workspace."]
    });
    let manifest_path = write_json(&xdg, "workspace-read.json", &manifest);
    let output = run_cli_in_workspace(
        &xdg,
        &workspace,
        &["run-skill", manifest_path.to_str().unwrap()],
        "y\n",
    );

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("JSON-escaped UTF-8"));
    assert!(stdout.contains(r#""first line\n\u001b[31mred\u001b[0m""#));
    assert!(!stdout.contains('\u{001b}'));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_workspace_write_requires_approval_and_never_overwrites() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();

    let mut manifest = json!({
        "format_version": 1,
        "id": "workspace.create-note",
        "version": "1.0.0",
        "name": "Create a workspace note",
        "description": "Create a new bounded UTF-8 text file.",
        "platforms": ["linux"],
        "applications": [],
        "preconditions": ["The target file does not exist."],
        "capabilities": ["workspace.write"],
        "steps": [{
            "id": "create-note",
            "operation": "workspace.write",
            "parameters": {"path": "created.txt", "contents": "generated\ntext"},
            "max_retries": 0
        }],
        "verification": [{
            "id": "note-created",
            "condition": "file_exists",
            "parameters": {"path": workspace.join("created.txt").to_str().unwrap()}
        }],
        "limitations": ["Creates a new file in the workspace root; never overwrites."]
    });
    let manifest_path = write_json(&xdg, "workspace-write.json", &manifest);
    let args = ["run-skill", manifest_path.to_str().unwrap()];

    let default_denied = run_cli_in_workspace(&xdg, &workspace, &args, "y\n");
    assert!(!default_denied.status.success());
    assert!(String::from_utf8_lossy(&default_denied.stderr).contains("workspace.write"));
    assert!(!workspace.join("created.txt").exists());

    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"workspace.write":"ask"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let first_run = run_cli_in_workspace(&xdg, &workspace, &args, "y\ny\n");
    assert!(
        first_run.status.success(),
        "{}",
        String::from_utf8_lossy(&first_run.stderr)
    );
    assert!(String::from_utf8_lossy(&first_run.stderr).contains(r#""generated\ntext""#));
    assert_eq!(
        fs::read(workspace.join("created.txt")).unwrap(),
        b"generated\ntext"
    );

    manifest["steps"][0]["parameters"]["contents"] = json!("replacement");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let second_run = run_cli_in_workspace(&xdg, &workspace, &args, "y\ny\n");
    assert!(second_run.status.success());
    assert_eq!(
        fs::read(workspace.join("created.txt")).unwrap(),
        b"generated\ntext"
    );
    assert!(String::from_utf8_lossy(&second_run.stdout).contains("Failed"));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_ui_activate_is_policy_gated_and_requires_separate_inspection_consent() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let manifest = json!({
        "format_version": 1,
        "id": "firefox.activate-save",
        "version": "1.0.0",
        "name": "Activate a Firefox button",
        "description": "Activate one exact accessible button in Firefox.",
        "platforms": ["linux"],
        "applications": ["firefox"],
        "preconditions": ["Firefox is open and the intended window is active."],
        "capabilities": ["ui.activate", "ui.observe"],
        "steps": [{
            "id": "activate-save",
            "operation": "ui.activate",
            "parameters": {"application": "firefox", "name": "Save"},
            "max_retries": 0
        }],
        "verification": [{
            "id": "saved-file",
            "condition": "file_exists",
            "parameters": {"path": workspace.join("saved.txt").to_str().unwrap()}
        }],
        "limitations": ["Activates only a uniquely named visible enabled button."]
    });
    let manifest_path = write_json(&xdg, "ui-activate.json", &manifest);
    let args = ["run-skill", manifest_path.to_str().unwrap()];

    let default_denied = run_cli_in_workspace(&xdg, &workspace, &args, "y\ny\n");
    assert!(!default_denied.status.success());
    assert!(String::from_utf8_lossy(&default_denied.stderr).contains("ui.activate"));

    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"ui.activate":"ask","ui.observe":"ask"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let declined = run_cli_in_workspace(&xdg, &workspace, &args, "y\ny\nn\n");
    assert!(
        declined.status.success(),
        "{}",
        String::from_utf8_lossy(&declined.stderr)
    );
    let stderr = String::from_utf8_lossy(&declined.stderr);
    assert!(stderr.contains("Inspect accessible names and roles"));
    assert!(stderr.contains("Authorize step 'activate-save' (ui.activate)"));
    assert!(String::from_utf8_lossy(&declined.stdout).contains("Cancelled"));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_ui_type_text_is_policy_gated_and_requires_separate_inspection_consent() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let manifest = json!({
        "format_version": 1,
        "id": "firefox.fill-search",
        "version": "1.0.0",
        "name": "Fill a Firefox search field",
        "description": "Enter reviewed text into one empty accessible field.",
        "platforms": ["linux"],
        "applications": ["firefox"],
        "preconditions": ["Firefox is open and the intended window is active."],
        "capabilities": ["ui.type_text", "ui.observe"],
        "steps": [{
            "id": "fill-search",
            "operation": "ui.type_text",
            "parameters": {
                "application": "firefox",
                "name": "Search",
                "text": "reviewed query"
            },
            "max_retries": 0
        }],
        "verification": [{
            "id": "search-file",
            "condition": "file_exists",
            "parameters": {"path": workspace.join("search-result.txt").to_str().unwrap()}
        }],
        "limitations": ["Types only into one uniquely named empty entry."]
    });
    let manifest_path = write_json(&xdg, "ui-type-text.json", &manifest);
    let args = ["run-skill", manifest_path.to_str().unwrap()];

    let default_denied = run_cli_in_workspace(&xdg, &workspace, &args, "y\ny\n");
    assert!(!default_denied.status.success());
    assert!(String::from_utf8_lossy(&default_denied.stderr).contains("ui.type_text"));

    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"ui.type_text":"ask","ui.observe":"ask"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let inspection_declined = run_cli_in_workspace(&xdg, &workspace, &args, "y\nn\n");
    assert!(
        inspection_declined.status.success(),
        "{}",
        String::from_utf8_lossy(&inspection_declined.stderr)
    );
    let inspection_stderr = String::from_utf8_lossy(&inspection_declined.stderr);
    assert!(inspection_stderr.contains("Inspect accessible names and roles"));
    assert!(inspection_stderr.contains("Authorize step 'fill-search' (ui.observe)"));
    assert!(!inspection_stderr.contains("Authorize step 'fill-search' (ui.type_text)"));
    assert!(String::from_utf8_lossy(&inspection_declined.stdout).contains("Cancelled"));

    let declined = run_cli_in_workspace(&xdg, &workspace, &args, "y\ny\nn\n");
    assert!(
        declined.status.success(),
        "{}",
        String::from_utf8_lossy(&declined.stderr)
    );
    let stderr = String::from_utf8_lossy(&declined.stderr);
    assert!(stderr.contains("Inspect accessible names and roles"));
    assert!(stderr.contains("Authorize step 'fill-search' (ui.observe)"));
    assert!(stderr.contains("Authorize step 'fill-search' (ui.type_text)"));
    assert!(stderr.contains(r#""reviewed query""#));
    assert!(String::from_utf8_lossy(&declined.stdout).contains("Cancelled"));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_window_title_verification_requires_observation_consent() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let expected_title = "Draft - LibreOffice Writer";
    let manifest = json!({
        "format_version": 1,
        "id": "writer.verify-window-title",
        "version": "1.0.0",
        "name": "Verify Writer window title",
        "description": "Check the active Writer window title.",
        "platforms": ["linux"],
        "applications": ["libreoffice-writer"],
        "preconditions": ["The intended Writer document is active."],
        "capabilities": ["ui.observe"],
        "steps": [{
            "id": "verify-window",
            "operation": "task.verify",
            "parameters": {},
            "max_retries": 0
        }],
        "verification": [{
            "id": "window-title",
            "condition": "window_title_matches",
            "parameters": {
                "application": "libreoffice-writer",
                "title": expected_title
            }
        }],
        "limitations": ["Checks only an exact active-window title."]
    });
    let manifest_path = write_json(&xdg, "window-title.json", &manifest);
    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"ui.observe":"ask"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let declined = run_cli_in_workspace(
        &xdg,
        &workspace,
        &["run-skill", manifest_path.to_str().unwrap()],
        "y\nn\n",
    );
    assert!(
        declined.status.success(),
        "{}",
        String::from_utf8_lossy(&declined.stderr)
    );
    let stderr = String::from_utf8_lossy(&declined.stderr);
    assert!(stderr.contains("window title exactly matches"));
    assert!(stderr.contains("Read bounded accessibility state"));
    let stdout = String::from_utf8_lossy(&declined.stdout);
    assert!(stdout.contains("VerificationDeclined"));
    assert!(!stdout.contains(expected_title));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_document_text_verification_requires_observation_consent() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let expected_text = "reviewed phrase";
    let manifest = json!({
        "format_version": 1,
        "id": "writer.verify-document-text",
        "version": "1.0.0",
        "name": "Verify Writer document text",
        "description": "Check that a reviewed phrase occurs in the active Writer document.",
        "platforms": ["linux"],
        "applications": ["libreoffice-writer"],
        "preconditions": ["The intended Writer document is active."],
        "capabilities": ["ui.observe"],
        "steps": [{
            "id": "verify-document",
            "operation": "task.verify",
            "parameters": {},
            "max_retries": 0
        }],
        "verification": [{
            "id": "document-text",
            "condition": "document_text_contains",
            "parameters": {
                "application": "libreoffice-writer",
                "text": expected_text
            }
        }],
        "limitations": ["Reads bounded active-document text only after observation consent."]
    });
    let manifest_path = write_json(&xdg, "document-text.json", &manifest);
    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"ui.observe":"ask"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let declined = run_cli_in_workspace(
        &xdg,
        &workspace,
        &["run-skill", manifest_path.to_str().unwrap()],
        "y\nn\n",
    );
    assert!(
        declined.status.success(),
        "{}",
        String::from_utf8_lossy(&declined.stderr)
    );
    let stderr = String::from_utf8_lossy(&declined.stderr);
    assert!(stderr.contains("Verify active LibreOffice Writer document contains"));
    assert!(stderr.contains(r#""reviewed phrase""#));
    assert!(stderr.contains("Read bounded accessibility state"));
    let stdout = String::from_utf8_lossy(&declined.stdout);
    assert!(stdout.contains("VerificationDeclined"));
    assert!(!stdout.contains("private document contents"));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_url_origin_verification_requires_observation_consent_and_hides_url_details() {
    let xdg = isolated_xdg_dir();
    let workspace = xdg.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let manifest = json!({
        "format_version": 1,
        "id": "browser.verify-origin",
        "version": "1.0.0",
        "name": "Verify browser origin",
        "description": "Check the active Firefox address-bar origin.",
        "platforms": ["linux"],
        "applications": ["firefox"],
        "preconditions": ["The intended Firefox page is active."],
        "capabilities": ["ui.observe"],
        "steps": [{
            "id": "verify-origin",
            "operation": "task.verify",
            "parameters": {},
            "max_retries": 0
        }],
        "verification": [{
            "id": "url-origin",
            "condition": "url_origin_matches",
            "parameters": {"url_ref": "task.url"}
        }],
        "limitations": ["Checks only the scheme, host, and effective port."]
    });
    let manifest_path = write_json(&xdg, "url-origin.json", &manifest);
    let policy_dir = xdg.join("forgeos");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy_path = policy_dir.join("tool-policy.json");
    fs::write(
        &policy_path,
        br#"{"format_version":1,"tools":{"ui.observe":"ask"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let task_url = "https://example.test/private/path?token=secret";
    let declined = run_cli_in_workspace(
        &xdg,
        &workspace,
        &["run-skill", manifest_path.to_str().unwrap(), task_url],
        "y\nn\n",
    );
    assert!(
        declined.status.success(),
        "{}",
        String::from_utf8_lossy(&declined.stderr)
    );
    let stderr = String::from_utf8_lossy(&declined.stderr);
    assert!(stderr.contains("address bar origin matches the task URL origin"));
    assert!(stderr.contains("Read bounded accessibility state"));
    let stdout = String::from_utf8_lossy(&declined.stdout);
    assert!(stdout.contains("VerificationDeclined"));
    assert!(!stdout.contains("/private/path"));
    assert!(!stdout.contains("token=secret"));
    assert!(!stderr.contains("/private/path"));
    assert!(!stderr.contains("token=secret"));

    fs::remove_dir_all(xdg).unwrap();
}

#[test]
fn eval_policy_defaults_and_history_retention() {
    let xdg = isolated_xdg_dir();

    let policy_out = run_cli(&xdg, &["policy", "status"]);
    assert!(policy_out.status.success());
    let stdout = String::from_utf8_lossy(&policy_out.stdout);
    assert!(!stdout.contains("auto"));

    assert!(run_cli(&xdg, &["history", "retention", "30"])
        .status
        .success());
    assert!(!run_cli(&xdg, &["history", "retention", "0"])
        .status
        .success());
    assert!(run_cli(&xdg, &["history", "retention", "none"])
        .status
        .success());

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
        &[
            "mcp",
            "add-stdio",
            "slack",
            "npx",
            "-y",
            "@modelcontextprotocol/server-slack"
        ]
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
