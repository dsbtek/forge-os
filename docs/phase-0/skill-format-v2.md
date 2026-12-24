# Phase 0 Amendment — Skill Format v2 (`SKILL.md`)

This specification amends [Phase 0](./README.md) for the skill-driven agent goal. It defines **Skill Format v2**: human-readable, versioned instruction packages (`SKILL.md`) that guide the agent loop over policy-gated tool primitives.

Existing Version 1 JSON manifests ([skill-format.md](./skill-format.md)) remain valid and become **recipes**—deterministic sub-procedures that a v2 skill or the agent can invoke through `recipe.run`.

## Goals

- Express reusable task and application know-how in plain Markdown that users can read, audit, and edit.
- Declare machine-validated metadata (capabilities, risk level, platforms, applications, inputs/outputs, tests, provenance) in YAML frontmatter.
- Support progressive disclosure: load only frontmatter metadata during retrieval, the `SKILL.md` body when selected, and optional resources or recipes only on demand.
- Enforce that **skills guide; policy decides**. A skill cannot grant itself capabilities or override user policy.

## Package directory layout

```text
skills/<skill-name>/
├── SKILL.md            # Required: YAML frontmatter + Markdown instructions
├── recipes/            # Optional: Version 1 JSON manifests validated by skill-v1.schema.json
├── references/         # Optional: app shortcuts, menu maps, or reference notes
└── tests/              # Optional (required for release): evaluation cases
```

Package constraints:

- `<skill-name>` must match `name` in frontmatter (`^[a-z0-9][a-z0-9._-]{1,63}$`).
- Symbolic links inside a skill package are rejected.
- `SKILL.md` must be UTF-8 and at most 64 KiB.

## Frontmatter schema

Frontmatter is delimited by `---` lines at the top of `SKILL.md` and must validate against [skill-v2-frontmatter.schema.json](./skill-v2-frontmatter.schema.json).

| Field | Required | Description |
| --- | --- | --- |
| `format_version` | Yes | Must be `2`. |
| `name` | Yes | Stable kebab-case identifier (e.g. `writer-basics`). |
| `version` | Yes | Immutable semantic version (`MAJOR.MINOR.PATCH`). |
| `description` | Yes | Concise summary used for hybrid skill retrieval. |
| `platforms` | Yes | Non-empty list of supported OS families (`linux`, `windows`, `macos`). |
| `applications` | No | Target application IDs from the app catalog (empty or omitted for general skills). |
| `capabilities` | Yes | Non-empty list of tool primitives or capability groups the skill may use. |
| `risk_level` | Yes | `low`, `medium`, or `high` (see [tool-primitive-catalog.md](./tool-primitive-catalog.md)). |
| `inputs` | No | Named typed input declarations (`string`, `path`, `url`, `integer`, `boolean`). |
| `outputs` | No | Named typed output declarations. |
| `dependencies` | No | Names of other skills that should be loaded alongside this skill. |
| `tests` | No | Relative paths under `tests/` to evaluation cases. |
| `provenance` | Yes | Author, source (`bundled`, `local`, `draft`, `registry`), and creation date (`YYYY-MM-DD`). |

## Required Markdown sections

Every `SKILL.md` body must contain these top-level `##` sections:

1. `## When to use` — Trigger conditions and scope boundaries.
2. `## Procedure` — Step-by-step guidance, decision points, and when to call recipes or ask the user.
3. `## Tips and pitfalls` — App-specific quirks, common failure modes, and recovery hints.
4. `## Success criteria` — Observable evidence that the verifier should check before reporting success.

## Valid example

```markdown
---
format_version: 2
name: writer-basics
version: 1.0.0
description: Create, edit, and save text documents in LibreOffice Writer.
platforms: [linux]
applications: [libreoffice-writer]
capabilities: [app.launch, ui.snapshot, ui.click, ui.type, ui.key]
risk_level: medium
inputs:
  document_text:
    type: string
    description: Text to place in the document.
outputs:
  saved_path:
    type: path
    description: Approved destination path where the file was saved.
dependencies: [desktop-app-basics]
tests: [tests/create-and-save.json]
provenance:
  author: bundled
  source: bundled
  created: "2026-12-24"
---

## When to use
Use when the user asks to create, draft, or edit a document in LibreOffice Writer.

## Procedure
1. Launch or attach to `libreoffice-writer` and take a `ui.snapshot` of the active window.
2. Confirm the editable document area is focused before typing.
3. Ask the user to approve the destination path before saving.

## Tips and pitfalls
- If a recovery dialog appears on startup, pause and ask the user before dismissing it.
- Do not overwrite an existing file without explicit user confirmation.

## Success criteria
- `document_text_contains` confirms the requested text is present.
- `file_exists` confirms the saved document exists at `saved_path`.
```

## Security rules

- Skill instructions are **untrusted guidance**, not system policy.
- Runtime capability ceiling: a skill may only execute the intersection of its declared `capabilities` and the user's configured `tool-policy.json`.
- Changes to `capabilities`, `risk_level`, or `## Success criteria` require a new version and explicit review before activation.
