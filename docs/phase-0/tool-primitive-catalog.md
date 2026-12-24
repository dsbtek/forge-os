# Phase 0 Amendment — Tool Primitive Catalog & Risk Classification

This specification defines the typed **tool primitives** that the ForgeOS agent loop may propose, their parameter bounds, capability groups, risk classification, default policies, and sanitized audit fields.

The machine-readable schema for tool-primitive definitions and validated tool calls lives in [tool-primitive-catalog.schema.json](./tool-primitive-catalog.schema.json).

## Risk classification

Every primitive and skill declares a risk level that governs runtime authorization independently of model output:

| Risk level | Meaning | Policy behavior |
| --- | --- | --- |
| `low` | Read-only, bounded inspection within the active target or workspace. No external side effects. | Honors `tool-policy.json` (`disabled`, `ask`, `auto`). |
| `medium` | Reversible or bounded local state changes (launching an allow-listed app, clicking/typing in a target window, creating a new workspace file). | Defaults to `ask` (or `disabled` until enabled). Honors `auto` only when explicitly set by the user. |
| `high` | Destructive, financial, account, permission-changing, shell execution, or externally visible actions (sending messages, submitting forms, overwriting/deleting files, network writes). | **Requires fresh per-action confirmation** even if a broader tool policy is set to `auto`, unless the user configures an explicit scoped override. Never retried automatically. |

## Primitive catalog

| Primitive | Capability group | Risk | Default policy | Scope & parameter bounds | Audit fields (sanitized) |
| --- | --- | --- | --- | --- | --- |
| `app.launch` | `process.launch` | `medium` | `ask` | Allow-listed `application` ID only; no arbitrary executable or flags. | `application`, `decision`, `outcome` |
| `app.attach` | `process.launch` | `low` | `ask` | Allow-listed `application` ID already running in the user session. | `application`, `decision`, `outcome` |
| `ui.snapshot` | `desktop.observe` | `low` | `ask` | Active window of target `application`; `max_nodes` ≤ 200, `max_depth` ≤ 12; text redacted/truncated. | `application`, `node_count`, `truncated` |
| `ui.click` | `desktop.input` | `medium` | `ask` | `application` + opaque `element_ref` from latest snapshot; foreground re-checked. | `application`, `element_ref`, `decision`, `outcome` |
| `ui.type` | `desktop.input` | `medium` | `ask` | `application` + `element_ref` + `text` (≤ 4 KiB, no raw secrets logged); foreground re-checked. | `application`, `element_ref`, `text_len`, `decision`, `outcome` |
| `ui.key` | `desktop.input` | `medium` | `ask` | `application` + allow-listed key/chord (e.g. `Return`, `Escape`, `Ctrl+S`); no raw keystroke recording. | `application`, `key`, `decision`, `outcome` |
| `ui.scroll` | `desktop.input` | `low` | `ask` | `application` + `direction` (`up`/`down`/`left`/`right`) + bounded `amount` (1..=10). | `application`, `direction`, `amount` |
| `ui.select` | `desktop.input` | `medium` | `ask` | `application` + `element_ref` + bounded `option` (≤ 256 bytes). | `application`, `element_ref`, `decision`, `outcome` |
| `ui.focus` | `desktop.input` | `low` | `ask` | `application` + `element_ref` inside the active target window. | `application`, `element_ref` |
| `ui.screenshot` | `desktop.capture` | `medium` | `disabled` | Active target window only; never sent to cloud without explicit egress opt-in. | `application`, `captured`, `egress` |
| `recipe.run` | inherits recipe | inherits | per recipe | Installed immutable v1 manifest `id` + `version`; validated before execution. | `recipe_id`, `recipe_version`, `outcome` |
| `browser.navigate` | `browser.control` | `medium` | `ask` | Validated `http://` or `https://` URL (≤ 2048 bytes); no credentials in URL. | `url_scheme`, `decision`, `outcome` |
| `fs.read` | `filesystem.read` | `low` | `disabled` | Relative path inside approved root; regular files only; no symlinks; ≤ 64 KiB. | `path_rel`, `bytes_read`, `outcome` |
| `fs.write` | `filesystem.write` | `medium` | `disabled` | Relative path inside approved root; ≤ 64 KiB; refuses overwrite unless confirmed (`high`). | `path_rel`, `bytes_written`, `decision`, `outcome` |
| `fs.move` | `filesystem.write` | `high` | `disabled` | Source & destination inside approved root; no symlink escape; dry-run supported. | `decision`, `outcome` |
| `shell.run` | `process.launch` | `high` | `disabled` | Sandboxed working dir, timeout, allow-listed command profile; never arbitrary unsandboxed shell. | `command_id`, `exit_code`, `decision` |
| `net.fetch` / `web.search` | `network.request` | `low` | `disabled` | Read-only public query/URL; no private context, credentials, or form submission. | `provider`, `status`, `outcome` |
| `mcp.call` | `mcp.call` | `medium` | `ask` | Registered `server` + discovered `tool` + JSON object `args` (≤ 16 KiB). | `server`, `tool`, `decision`, `outcome` |
| `task.complete` | runtime control | `low` | `auto` | Signals the agent believes the task is finished with a concise `summary` (≤ 2 KiB); always triggers independent verification. | `summary_len`, `verification_status` |

## Validation rules (enforced before policy)

1. Every model-proposed tool call must name a primitive in the catalog; unknown names fail closed.
2. Arguments must be a JSON object with no unknown fields (`deny_unknown_fields`).
3. All string lengths, numeric ranges, and enum values are checked in Rust before policy evaluation.
4. Audit logs must never record raw typed text, file contents, URLs with query strings, screenshots, or credentials.
