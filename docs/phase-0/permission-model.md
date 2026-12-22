# Phase 0 Permission Model

## Security boundary

The user grants ForgeOS limited capabilities. A model-generated plan, application content, or saved skill cannot create or broaden a grant. The Rust runtime must authorize every action immediately before dispatching it to an application adapter.

Unknown capabilities and unavailable controls are denied. A denial must be visible in the task result; the agent must not retry through a different, broader mechanism.

## Grant scopes

| Scope | Meaning | Default |
| --- | --- | --- |
| `app.launch` | Launch an allow-listed desktop application | Ask before launch |
| `ui.observe` | Read bounded accessible state from the active, task-approved application | Ask before each observation; do not store or send the result |
| `ui.activate` | Activate a specific observed control | Ask per task; sensitive actions still require confirmation |
| `ui.type_text` | Enter user-provided or reviewed text in a specific control | Ask per task; never read clipboard implicitly |
| `browser.navigate` | Open an explicitly supplied HTTP(S) URL in Firefox | Show the normalized URL and require confirmation for each navigation |
| `document.create` | Create a new Writer document at a user-approved location | Ask per task |
| `document.edit` | Edit a user-selected document | Ask per task |
| `web.search` | Read-only public web search | Disabled by default (configurable via `tool-policy.json`) |
| `workspace.read` | Read files scoped to the active workspace | Disabled by default (configurable via `tool-policy.json`) |
| `workspace.write` | Write or update files in the active workspace | Disabled by default (configurable via `tool-policy.json`) |
| `document.overwrite` | Replace existing document contents | Fresh confirmation for each operation |
| `file.delete` | Delete a file or document | Denied in the initial profile |
| `shell.execute` | Run an operating-system command | Denied in the initial profile |
| `credential.access` | Read or enter stored credentials, cookies, or secrets | Denied in the initial profile |
| `screen.capture` | Capture pixels from the desktop | Denied by default; not required for Phase 0 |
| `network.upload` | Send local data to a remote destination | Denied unless explicitly approved for a specific user task |

Approvals may be granted once for a task or configured per tool in `$XDG_DATA_HOME/forgeos/tool-policy.json` (`disabled`, `ask` for human-in-the-loop, or `auto` when explicitly toggled by the user via `forgeos policy set`). Defaults remain `ask` or `disabled`; `auto` is never enabled by default. A skill can declare required capabilities or retrieve domain guidance, but it cannot grant or broaden permissions.

## Risk and approval rules

1. **Low-risk, read-only observation:** limit observations to the active application and current task; provide a visible indication while observation is active.
2. **Reversible interaction:** require task-level approval for actions such as navigation, typing, or creating a new document.
3. **Consequential actions:** obtain fresh confirmation immediately before form submission, sending, purchasing, publishing, account changes, downloads, overwrites, or sharing.
4. **Prohibited actions:** deny shell execution, credential access, silent screen capture, destructive file operations, and privilege elevation in the initial profile.
5. **Uncertain state:** stop and ask instead of guessing, retrying broadly, or changing the permission scope.

The action category is determined by the runtime policy, not by model self-classification or skill-provided labels.

Firefox navigation verification requires separate consent from navigation. It inspects a bounded accessibility tree, reads text-entry labels only within Firefox toolbars, stops at web-document roles, and reads text only from a recognized address bar. The value is not retained or sent; an exact match verifies the displayed address only, not page-load completion or site content.

## Teaching controls

- Teaching starts only after an explicit user command and shows a persistent active indicator.
- The user can pause or stop teaching immediately; stopping also stops further capture.
- Capture is limited to the selected application's active window and the minimum structured observations needed to form a workflow.
- The initial Linux recorder may collect focus, state, selection, and accessibility-tree-change events only. It must not subscribe to keyboard or text-change events; accessible names can still contain private or typed text and must be reviewable and redacted by default.
- A CLI teaching indicator is visible in the terminal; it is not a desktop-wide overlay.
- A one-shot observation reads only a bounded set of accessible names and roles from the selected application's active window. UI labels may contain private information; show that warning before consent. Do not store the result or send it to the model.
- Do not collect global keystrokes, clipboard contents, passwords, hidden windows, or background activity.
- Do not save raw screenshots by default. If a future feature needs them, it requires separate per-session consent and an explicit review/redaction step.
- Before a demonstration becomes a skill, let the user inspect, redact, rename, save, or discard it.
- Discarding a demonstration clears its temporary raw data.

## Execution controls

- Show the selected skill, target application, and concise plan before starting.
- Display progress and provide an always-available stop/cancel control.
- Check the foreground application and expected state before each consequential step.
- Use bounded timeouts and retries; unexpected state or permission denial ends the affected step safely.
- Cancellation prevents new actions. If an operation is already in progress, stop at the earliest safe boundary and report what may have completed.
- Report `succeeded`, `partially_succeeded`, `failed`, or `cancelled`; never turn an attempted action into a success claim without verification.

## Data handling

- Store approved skills and task metadata locally. Do not upload data in the initial profile.
- Keep temporary observation separate from saved skills and task history.
- Do not log document contents, page text, typed secrets, raw screenshots, or full action traces.
- Provide user controls to inspect and delete skills, task history, and any retained demonstration data.
- Clear discarded temporary demonstrations immediately. Retention for saved skills and task history must be visible and configurable before execution features ship.
- Any future cloud contribution requires separate opt-in, preview, minimization, and queue-clear controls.

## Required enforcement tests

- Unknown and undeclared capabilities are denied even if present in a model plan or skill.
- A skill cannot execute overwrite, upload, form submission, or other consequential actions without fresh confirmation.
- Stopping teaching ends capture; discarded temporary data is not retained.
- A task cannot act on a different foreground application than the one it was authorized for.
- A denied or failed action is reported as such, with no silent fallback to shell, screenshot, or coordinate control.
