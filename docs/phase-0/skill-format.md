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
| `applications` | Allow-listed application identifiers |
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
| `task.verify` | `ui.observe` | Verify an explicit condition, not model confidence |

Shell commands, arbitrary scripts, credential access, deletion, and automatic form submission are not valid Version 1 operations.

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

## Compatibility and provenance

Every saved skill is immutable by version. Updates create a new version and preserve the prior one for rollback. The manifest format includes a format version so future versions can reject or migrate older content explicitly.

Locally created skills may record creator, creation time, and source demonstration as local metadata. Such provenance is private and is not included in shared artifacts by default. Remote distribution and cryptographic signatures are deferred until the optional registry phase.
