# ForgeOS Roadmap

This roadmap turns the mission into a sequence of testable capabilities. Each phase should produce a useful, locally runnable increment. Cloud contribution and cross-machine learning are later extensions, not prerequisites for desktop automation.

## Phase 0 — Define the safe operating boundary

**Build**

- Set the initial Linux desktop profile and first applications in the [Phase 0 scope](./phase-0/platform-scope.md).
- Define action grants, teaching controls, sensitive-action approvals, and data handling in the [permission model](./phase-0/permission-model.md).
- Specify a versioned skill format and machine-readable schema in the [skill format](./phase-0/skill-format.md).
- Record threats and required controls in the [threat model](./phase-0/threat-model.md).

**Exit criteria**

- The target OS profile and initial applications are explicit, with unsupported environments clearly identified.
- The permission model defines default-deny behavior, approvals, cancellation, and data retention.
- The skill schema validates a sample workflow and requires declared capabilities and verification.
- Threat cases map to concrete mitigations and testable acceptance criteria.

Phase 0 produces specifications; it does not yet enable desktop observation or action. Runtime enforcement and user-facing controls are implemented in later phases.

## Phase 1 — Local agent foundation

**Build**

- Create the Rust agent process and task lifecycle: accept, plan, authorize, execute, verify, and report.
- Add a local model gateway using the OpenAI-compatible `llama.cpp` API described in the model integration guide.
- Add local configuration, structured logs with sensitive content excluded, and a user-visible execution trace.
- Define interfaces for application discovery, launch, observation, action, and verification.
- Keep typed and spoken (voice-to-text / text-to-voice) conversation input/output separate from action authorization and execution.

**Exit criteria**

- The agent can receive a task, call a local model, return a structured plan, and report a clear result without cloud access.
- Model output is treated as untrusted input and cannot directly bypass action policy.

## Phase 2 — Launch and control one application

**Build**

- Select one supported operating system and a small set of target applications for the first prototype.
- Implement a controlled application catalog with validated launch targets and explicit arguments.
- Prefer application APIs, accessibility/UI automation interfaces, or other stable semantic controls over blind coordinate replay.
- Add foreground-app checks, timeouts, cancellation, and safe handling for missing or unexpected UI state.

**Implemented initial slices:** `cargo run -- launch firefox` and `cargo run -- launch writer` start fixed allow-listed executables after an interactive confirmation. `cargo run -- observe firefox` and `cargo run -- observe writer` ask separately for consent, then read a bounded set of accessible names and roles from the selected application's active window. Observation is local, read-only, and not stored or sent to the model; clicking and typing remain disabled.

**Exit criteria**

- A user can request an allowed application launch and see which application ForgeOS intends to open.
- Unsupported applications and launch requests outside the configured policy fail clearly without attempting execution.
- The agent can observe a bounded accessibility tree for the selected application's active window; readiness verification remains future work.

## Phase 3 — Explicit teaching and local skill capture

**Build**

- Add a deliberate teach mode with a clear start/stop indicator and an explanation of what is captured.
- Capture only target-app focus, state, selection, and accessibility-tree events during an explicitly started session; do not subscribe to keyboard or text-change events.
- Let the user pause, stop, cancel, review, redact names by default, rename, and discard a demonstration before saving it.
- Store reviewed local drafts separately from executable skill manifests and private episodic memory.

**Exit criteria**

- The user can teach one supported application flow, inspect/redact the semantic trace, and explicitly save or discard a local reference draft.
- Drafts are non-executable, remain local, and are not sent to the model or shared.
- Teach mode has explicit pause, stop, and cancel controls plus a bounded duration and event count.

**Implemented initial slice:** `cargo run -- teach firefox` and `cargo run -- teach writer` capture at most 50 events for up to 10 minutes from the selected application's active window. The user controls the session in the terminal; names are redacted by default during review, and saving requires a second explicit confirmation. Drafts are private local JSON files marked `executable: false`. Conversion into Version 1 skill manifests and action authoring remain future work because AT-SPI events do not reliably identify user intent, clicks, or typed text.

## Phase 4 — Replay, adaptation, and verification

**Build**

- Dynamically retrieve relevant skills from the local library for a natural-language request (e.g., internet-browsing or coding skills) using semantic and keyword retrieval instead of pre-configured, hardcoded matching, and check prerequisites before execution.
- Show a concise action plan and enforce user-configurable per-tool policies (`disabled`, `ask` for human-in-the-loop approval, or `auto` when explicitly toggled by the user).
- Execute steps against observed application state, with bounded retries and recovery paths.
- Add task-specific verification, such as checking a visible state change, a saved record, or an expected file.
- Stop and ask when the interface differs materially from the learned workflow.
- Add an explicit read-only internet-search tool for tasks needing current public information. Show the query and sources, treat results as untrusted evidence, and require separate authorization for any desktop action based on them.
- Do not send private task context, desktop observations, or credentials to a search provider; do not submit forms or initiate downloads as part of search.

**Exit criteria**

- A user can ask ForgeOS to run a saved workflow, observe progress, and cancel it.
- Each task ends with verified success, partial completion, or a specific failure reason.
- Destructive or externally consequential actions cannot be silently replayed from a demonstration.

**Implemented initial slices:** `cargo run -- navigate <HTTP(S)-URL>` validates and normalizes a user-supplied URL, shows it for confirmation, then starts Firefox with a fixed `--new-window` argument. A separate consent prompt can authorize a bounded read-only AT-SPI check of Firefox toolbar text-entry labels and address-bar value; web-page content is not traversed, and only an exact normalized URL match is reported as verified. This verifies the address-bar destination, not page-load completion or site content. The CLI validates a bounded, strict Version 1 manifest and can run only the single-step user-URL Firefox navigation shape, with explicit action confirmation and separate verification consent. That supported shape can be installed into a private local registry, listed, and run by exact ID/version; the installer rejects attempts to overwrite an existing version. `cargo run -- run-task <task> <URL>` conservatively matches only explicit Firefox/browser navigation wording, uses no model for selection, and stops if the match is absent or ambiguous. Cancellation during a multi-step workflow, other operation execution, and the full Phase 4 exit criteria remain future work.

## Phase 5 — Memory, refinement, and reliability

**Build**

- Add local task history and semantic memory with explicit scopes, retention, inspection, and deletion.
- Keep scratchpad/model orchestration separate from durable user-facing history, following the memory-mode patterns in the model integration guide.
- Allow users to correct a skill after failed or changed application flows and preserve its previous version.
- Build repeatable evaluation cases for success, recovery, unexpected UI changes, and permission denial.

**Exit criteria**

- A user can review and delete stored task data and can revert a skill to a prior version.
- Evaluations detect regressions in both completion and safety behavior.
- The agent does not confuse inferred outcomes with independently verified results.

**Implemented initial slices:** Opt-in navigation history is disabled by default and records both direct Firefox navigation and saved-skill runs. It stores only the run source, optional skill ID/version, timestamp, and outcome; excludes task text, URLs, and observed UI content; retains at most 100 entries; and provides CLI status, list, enable/disable, and user-confirmed clear operations. The local skill registry keeps installed versions immutable and supports explicit activation and rollback between versions. Semantic memory, history for other task types, retention-by-age settings, and automated skill correction remain future work.

## Phase 6 — Broaden platform and application coverage

**Build**

- Add application adapters behind stable interfaces rather than coupling task logic to one automation backend.
- Expand operating-system and application coverage based on user demand and test availability.
- Test accessibility, localization, scaling, latency, and application-version differences.
- Publish compatibility metadata and clearly communicate unsupported workflows.
- Add optional voice-to-text (STT) task input and text-to-voice (TTS) spoken responses so users can either speak to the agent or type, with explicit microphone permission, a visible listening/speaking state, user-controlled stop, local-first processing, and no raw-audio retention by default.
- Add policy-gated connections to external MCP (Model Context Protocol) servers (e.g., Slack, GitHub, or local tools) over `stdio` or HTTP(S), with explicit server registration, tool discovery, and per-tool approval policy (`mcp.call`).

**Exit criteria**

- Each supported platform/application combination has its own execution and verification coverage.
- A skill is offered only where its declared requirements and permissions are satisfied.
- Voice-to-text input and text-to-voice output can be enabled or disabled independently of desktop action permissions.
- External MCP tool calls are governed by `tool-policy.json` (`disabled`, `ask`, or `auto`) and treat external server responses as untrusted data.

## Phase 7 — Optional shared learning and distribution

**Build**

- Add a separate, disabled-by-default contribution setting with local filtering, preview, and queue controls.
- Accept only schema-validated, minimized evidence under an explicit consent policy; do not upload raw desktop traces by default.
- Evaluate candidate skill improvements in isolation and publish immutable, signed packages.
- Add staged rollout, local signature and compatibility checks, revocation, and rollback.

**Exit criteria**

- Local task execution works with contribution disabled or the network unavailable.
- A user can stop contribution and clear pending uploads.
- No candidate skill is installed without integrity verification and local policy checks.
- Releases can be halted and rolled back without requiring a healthy cloud service.

## Product measures

Track a small set of measures across phases:

| Measure | What it evaluates |
| --- | --- |
| Verified completion rate | Whether tasks achieve their stated outcome |
| False-success rate | Whether ForgeOS reports success without sufficient evidence |
| Recovery and cancellation | Whether the agent handles errors and user stop requests correctly |
| User intervention rate | Whether the workflow is understandable and appropriately cautious |
| Permission-policy violations | Whether actions exceed the user's grant |
| Privacy-policy violations | Whether data is captured, retained, or shared outside policy |
| Regression rate | Whether a skill or release breaks previously supported tasks |

Establish baselines on a representative, consented task set before setting numeric targets. Report results by task, platform, application, and verification method where sample sizes allow.

See the [mission](./mission.md) for product principles and [techstach](./techstach.md) for the proposed stack.
