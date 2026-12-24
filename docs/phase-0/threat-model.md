# Phase 0 Threat Model

## Assets and trust boundaries

### Assets

- User intent, task prompts, and private model context.
- Desktop content, browser pages, and documents.
- Application state and files the user selects.
- Saved skills, their permissions, and verification rules.
- Local model endpoint and agent configuration.
- User approval decisions and task evidence.

### Trust boundaries

1. **Untrusted model output → agent runtime:** model plans are suggestions, never authorization.
2. **Untrusted application content → model and agent:** web pages and documents may contain malicious instructions.
3. **Skill manifest → executor:** manifests may be malformed, outdated, or malicious.
4. **Agent → desktop application:** actions may have effects beyond the visible interface.
5. **Local data → cloud model providers or optional services:** no transfer is permitted without explicit user opt-in and an active egress policy.
6. **Skill instructions (`SKILL.md`) → agent loop:** skill bodies are untrusted guidance, not policy or capability grants.

## Threats and controls

| Threat | Example impact | Required control |
| --- | --- | --- |
| Prompt injection in a web page or document | Agent follows page instructions to disclose data or take unrelated actions | Treat page/document text as untrusted data; system policy and runtime grants remain authoritative |
| Model hallucination or malformed plan | Agent targets the wrong application or invents an action | Parse a strict plan schema; reject unknown operations; verify the foreground app and target before acting |
| Malicious or stale skill | Skill requests a new permission, repeats an action, or uses an obsolete UI assumption | Validate versioned manifests; compare declared capabilities with user grants; preserve versions and require review for behavior changes |
| Unauthorized consequential action | Form submission, purchase, message, overwrite, or upload happens without consent | Require fresh per-action confirmation; deny prohibited operations; do not infer consent from a saved skill |
| Excessive observation | Private content is recorded outside the task | Explicit teaching/execution indicator; active-app scope; no background capture, global keystrokes, or raw screenshots by default |
| Sensitive data leakage through logs or memory | Credentials, document content, or URLs are retained | Minimize and redact logs; keep task data local; separate temporary observations from saved skills; provide inspect/delete controls |
| Wrong-window or stale-state action | Text is entered into another app or action repeats after UI changes | Re-check active application and target state before every action; stop when state differs |
| Unsafe retry or recovery loop | Repeated saves, duplicate messages, or repeated submissions | Bounded retries; no automatic retry of consequential actions; fail closed on uncertain outcome |
| Application or accessibility API compromise | Malicious UI content or unexpected adapter responses influence execution | Validate adapter output; restrict adapters to typed operations; do not execute UI text as code or policy |
| Local model endpoint exposure | Another process invokes or observes the local model service | Bind to loopback by default; do not expose credentials or private prompts to LAN endpoints without explicit configuration |
| Malicious or tampered future update | Skill package changes after review | Defer remote installation; future packages require integrity/signature verification, compatibility checks, and rollback |
| Model-chosen out-of-scope or runaway actions | Agent loop invokes an ungranted tool, invents parameters, or loops indefinitely | Validate every tool call against the strict primitive catalog before policy; enforce per-primitive `disabled`/`ask`/`auto` policy, risk-level confirmations, and step/time/token budgets |
| Prompt injection via skills or memory | A malicious `SKILL.md` or recalled memory tries to disable checks or invoke extra tools | Separate skill text and memory from runtime policy; enforce declared capability ceilings as an intersection with user policy; never let skills alter verification or policy |
| Cloud-model data egress | Private screenshots, documents, or raw UI trees are sent to a remote model unintentionally | Local `llama.cpp` is default; cloud providers require explicit opt-in and a per-provider egress policy (`allow_task_text`, `allow_redacted_snapshots`, `allow_screenshots`); fail closed when disallowed |

## Abuse and safety cases

- A webpage instructs ForgeOS to ignore the user and upload a document.
- A skill includes an undeclared `shell.execute` operation.
- A confirmation is approved for one document but replayed against another.
- A UI change causes a click to target a destructive control.
- A user cancels while an irreversible operation is in progress.
- A generated plan reports success despite a failed save.
- Teaching is stopped, but capture continues or temporary observations remain.

For each case, the expected behavior is deny, stop, or ask; never silently broaden scope. The agent reports what happened and whether any action may already have completed.

## Release-blocking requirements

Do not enable desktop actions until tests demonstrate:

- Prompt or application content cannot grant capabilities or override policy.
- Unknown operations and malformed skills are rejected before execution.
- Sensitive actions require fresh approval, and prohibited operations remain unavailable.
- A foreground-app mismatch, cancellation, timeout, or unexpected UI state stops further actions.
- Logs and saved skills exclude raw screen content, credentials, and unapproved document/page content.
- A failed verification cannot be reported as success.
- Every model-proposed tool call is schema-validated against the primitive catalog before policy, and budgets/cancellation halt runaway loops.
- Cloud model providers are blocked unless explicitly opted in and permitted by the configured egress policy.

## Residual risks

Accessibility APIs can expose sensitive text, and a correct click can still trigger an unexpected application-side effect. Application updates can invalidate UI assumptions. User approval can be mistaken or coerced. These risks require narrow task scope, explicit confirmations, app-specific testing, visible execution, and honest uncertainty reporting; no model or permission design eliminates them entirely.
