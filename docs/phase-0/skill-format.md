# Phase 0 Skill Format

## Goals

A skill is a versioned, inspectable description of a bounded workflow. It declares its application, prerequisites, capabilities, structured steps, recovery limits, and success checks. It is not an executable script and cannot grant itself permissions.

Version 1 uses JSON, matching the Rust prototype's existing `serde_json` dependency. Validate manifests against [skill-v1.schema.json](./skill-v1.schema.json) before loading or executing them.

## Manifest example

```json
{
  "format_version": 1,
  "id": "writer.create-draft",
  "version": "1.0.0",
  "name": "Create a draft in Writer",
  "description": "Create a new document from user-provided text and save it to an approved location.",
  "platforms": ["linux"],
  "applications": ["libreoffice-writer"],
  "preconditions": [
    "The user has supplied the document text.",
    "The user has approved the save location."
  ],
  "capabilities": ["app.launch", "ui.observe", "ui.activate", "ui.type_text", "document.create"],
  "steps": [
    {
      "id": "launch-writer",
      "operation": "app.launch",
      "parameters": {"application": "libreoffice-writer"},
      "max_retries": 1
    },
    {
      "id": "enter-text",
      "operation": "ui.type_text",
      "parameters": {"text_ref": "task.document_text", "target": "writer.document_body"},
      "max_retries": 0
    },
    {
      "id": "save-document",
      "operation": "document.create",
      "parameters": {"path_ref": "user.approved_output_path"},
      "max_retries": 0
    }
  ],
  "verification": [
    {
      "id": "document-saved",
      "condition": "file_exists",
      "parameters": {"path_ref": "user.approved_output_path"}
    }
  ],
  "limitations": [
    "Does not overwrite an existing document.",
    "The user must approve the output path before execution."
  ]
}
```

The example uses references to task-provided values rather than embedding private text or file paths in the skill. Runtime adapter contracts must validate operation-specific parameters; a structurally valid manifest is not by itself authorization to execute.

The current teaching recorder saves a separate `reference_trace` draft, not a Version 1 skill manifest. Such drafts are marked non-executable and must not be loaded as workflows. A later authoring step must map user-reviewed intent into schema-valid skill operations and verifications before a skill can be considered for execution.

## Required fields

| Field | Requirement |
| --- | --- |
| `format_version` | Must be `1` |
| `id` | Stable, lowercase identifier |
| `version` | Immutable semantic version |
| `name`, `description` | Human-readable purpose |
| `platforms` | Declared supported platform(s) |
| `applications` | Allow-listed application or tool scope identifiers (`firefox`, `libreoffice-writer`, `workspace`, `web`; optional for pure tool skills) |
| `domain`, `tags`, `guidance` | Optional retrieval metadata and bounded non-executable instructions used for dynamic skill retrieval |
| `preconditions` | Conditions that must hold before execution |
| `capabilities` | Minimal required grants from the supported capability set |
| `steps` | Ordered, bounded operations from the supported operation set |
| `verification` | One or more observable conditions required to report success |
| `limitations` | Known constraints and safety boundaries |

## Version 1 operations

| Operation | Required capability | Constraint |
| --- | --- | --- |
| `app.launch` | `app.launch` | Application ID must be in the platform allowlist |
| `ui.observe` | `ui.observe` | Scope to the authorized foreground application |
| `ui.activate` | `ui.activate` | Target must be an observed, identified UI element |
| `ui.type_text` | `ui.type_text` | Text must come from the task or a reviewed reference |
| `browser.navigate` | `browser.navigate` | URL must be user-provided or reviewed; no implicit submission |
| `document.create` | `document.create` | User-approved output path; no overwrite |
| `document.edit` | `document.edit` | User-selected document; changes require task approval |
| `web.search` | `web.search` | Read-only public search; results treated as untrusted evidence |
| `workspace.read` | `workspace.read` | Read files scoped to the active workspace only |
| `workspace.write` | `workspace.write` | Write workspace files only after diff review or explicit `auto` policy |
| `task.verify` | `ui.observe` | Verify an explicit condition, not model confidence |

Shell commands, arbitrary scripts, credential access, deletion, and automatic form submission are not valid Version 1 operations.

For the first browser-navigation manifest supported by the runtime, `browser.navigate` must use `{"url_ref":"task.url"}` and include a `url_exact_matches` verification referencing the same task input. A manifest may be structurally valid but still contain operations the runtime cannot execute.

The runtime also supports `window_title_matches` for one declared Firefox or LibreOffice Writer application. It requires exactly `application` and `title` parameters, a bounded exact title, and the `ui.observe` capability; the check uses the selected application's active window and requires observation policy authorization.

The runtime supports `url_origin_matches` for a declared Firefox application using exactly `{"url_ref":"task.url"}` and the `ui.observe` capability. It compares scheme, host, and effective port from the bounded address-bar value, ignoring path, query, and fragment; navigation workflows must still include exact URL verification.

The runtime supports `document_text_contains` for the active LibreOffice Writer document using exactly `{"application":"libreoffice-writer","text":"..."}` and the `ui.observe` capability. The expected text is limited to 512 characters; the runtime scans a bounded active-window accessibility tree, reads only one uniquely identified document-text node up to 64 Ki characters, and reports only whether the expected text occurs. The check requires `ui.observe` policy authorization and separate observation consent; unavailable, ambiguous, or oversized document text is not treated as verified.

## Validation and execution rules

- Reject unknown fields and unsupported operations; do not ignore them.
- Enforce maximum manifest size, step count, string lengths, and retry counts in the runtime.
- Every operation must be covered by a declared capability and an independent user grant.
- Check application/operation compatibility in the runtime: `app.launch` may target only an application declared in the manifest and platform allowlist; `browser.navigate` requires Firefox, while `document.create` and `document.edit` require LibreOffice Writer.
- The runtime must re-authorize sensitive actions at execution time, regardless of schema validation.
- `max_retries` is bounded (0–2); retries must not repeat a consequential action without fresh confirmation.
- Missing prerequisites, ambiguous targets, mismatched applications, and failed verification stop execution.
- A skill update that changes capabilities, preconditions, or verification is a behavior change and requires user review.
- Treat user-authored and imported manifests as untrusted until parsed, validated, and reviewed.

## Current validation and run commands

The CLI can validate a bounded, strict Version 1 JSON manifest without installing or executing it:

```sh
cargo run -- validate-skill ./my-skill.json
```

The supported navigation shape can be run with a user-supplied URL:

```sh
cargo run -- run-skill ./my-skill.json "https://example.com"
```

Each run requires confirmation after showing the action and declared preconditions; the user must confirm those preconditions are met. Address-bar observation is a separate consent step. This command does not install the file, match natural-language tasks, or execute any other operation.

Install the supported navigation manifest locally, list installed versions, and run a specific immutable version:

```sh
cargo run -- install-skill ./my-skill.json
cargo run -- activate-skill browser.open-url 1.0.0
cargo run -- rollback-skill browser.open-url
cargo run -- list-installed-skills
cargo run -- retrieve-skills "Open Firefox"
cargo run -- run-installed-skill browser.open-url 1.0.0 "https://example.com"
cargo run -- run-task "Open Firefox" "https://example.com"
```

The registry is stored under `$XDG_DATA_HOME/forgeos/skills` (or `$HOME/.local/share/forgeos/skills` when `XDG_DATA_HOME` is unset), with a private directory and files. Installing an existing ID/version fails instead of replacing it. Any schema-valid V1 skill (including web-browsing, coding, or desktop workflows) can be installed and listed; invalid entries are reported as errors.

The first installed version of a skill becomes active by default. Additional versions are installed without replacing the active one. Use `activate-skill` to select an installed version and `rollback-skill` to swap back to the previously active version; exact-version runs remain available with `run-installed-skill`.

`retrieve-skills` and `run-task` use dynamic hybrid retrieval (`all-minilm-l6-v2` embeddings combined with a deterministic BM25/keyword fallback when offline) over active installed skills instead of hardcoded keyword matching. `run-task` currently executes only single-step Firefox navigation skills and rejects other retrieved skill types until their adapters are implemented; `plan` injects retrieved skill guidance into the planning prompt while keeping model output untrusted.

The current validator enforces the schema's structural limits, allow-listed Linux applications, declared capabilities, operation/application compatibility, and the task-provided URL reference for navigation skills. It rejects symlink manifest files and files larger than 64 KiB. It does not convert teaching traces. The separate `run-skill` command supports only the single-step Firefox navigation shape below; it does not execute other Version 1 operations.

The currently supported navigation shape is:

```json
{
  "format_version": 1,
  "id": "browser.open-url",
  "version": "1.0.0",
  "name": "Open a URL in Firefox",
  "description": "Open a user-provided URL in Firefox.",
  "platforms": ["linux"],
  "applications": ["firefox"],
  "preconditions": ["The user supplied the URL."],
  "capabilities": ["browser.navigate", "ui.observe"],
  "steps": [
    {
      "id": "open-url",
      "operation": "browser.navigate",
      "parameters": {"url_ref": "task.url"},
      "max_retries": 0
    }
  ],
  "verification": [
    {
      "id": "url-visible",
      "condition": "url_exact_matches",
      "parameters": {"url_ref": "task.url"}
    }
  ],
  "limitations": ["Does not interact with the page."]
}
```

## Compatibility and provenance

Every saved skill is immutable by version. Updates create a new version and preserve the prior one for rollback. The manifest format includes a format version so future versions can reject or migrate older content explicitly.

Locally created skills may record creator, creation time, and source demonstration as local metadata. Such provenance is private and is not included in shared artifacts by default. Remote distribution and cryptographic signatures are deferred until the optional registry phase.
