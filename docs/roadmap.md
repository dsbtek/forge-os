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

**Implemented initial slices:** `cargo run -- launch firefox` and `cargo run -- launch writer` start fixed allow-listed executables after an interactive confirmation. `cargo run -- observe firefox` and `cargo run -- observe writer` ask separately for consent, then read a bounded set of accessible names and roles from the selected application's active window. Observation is local, read-only, and not stored or sent to the model; general clicking and typing remain disabled, apart from the narrowly scoped Phase 4 button and text-entry actions.

**Exit criteria**

- A user can request an allowed application launch and see which application ForgeOS intends to open.
- Unsupported applications and launch requests outside the configured policy fail clearly without attempting execution.
- The agent can observe a bounded accessibility tree for the selected application's active window; launch readiness can be checked with an optional active-window check, while broader readiness verification remains future work.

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

**Implemented initial slices:** `cargo run -- navigate <HTTP(S)-URL>` validates and normalizes a user-supplied URL, shows it for confirmation, then starts Firefox with a fixed `--new-window` argument. A separate consent prompt can authorize a bounded read-only AT-SPI check of Firefox toolbar text-entry labels and address-bar value; web-page content is not traversed, and only an exact normalized URL match is reported as verified. This verifies the address-bar destination, not page-load completion or site content. The strict Version 1 runner supports bounded multi-step manifests made from the implemented operations described below, with per-step policy authorization and verification. The local installer and registry still accept only the supported Firefox navigation shape, reject attempts to overwrite an existing version, and run exact IDs/versions. `cargo run -- run-task <task> <URL>` conservatively matches only explicit Firefox/browser navigation wording, uses no model for selection, and stops if the match is absent or ambiguous. The runner checks for cancellation between steps; interruption of in-flight operations and the full Phase 4 exit criteria remain future work.

**Implemented additional slices:** `workspace.read` can read a UTF-8 text file from the current working directory after its tool policy authorizes the step. It accepts only a relative path, refuses symbolic links and non-regular files, caps reads at 64 KiB, and prints contents JSON-escaped. `workspace.write` can create a new UTF-8 file directly in the workspace root after explicit per-step approval or an explicit `auto` policy; in `ask` mode, the approval prompt displays the JSON-escaped contents for review. It caps content at 64 KiB, creates files with private permissions, and refuses existing paths rather than overwriting them. Workspace edits, nested-path writes, and other unsupported operations remain disabled.

**Implemented additional slice:** `ui.activate` accepts a declared Firefox or LibreOffice Writer target and an exact accessible button name. It requires both `ui.observe` and `ui.activate` capabilities and policies; `ui.activate` is disabled by default. The runtime inspects only the active window, skips Firefox page content, and refuses truncated trees, duplicate names, hidden/disabled controls, non-button roles, or anything without one machine-readable `click` action. It never retries the action. This is not general UI automation; document editing, arbitrary web-page interaction, and other unsupported operations remain future work.

**Implemented additional slice:** `ui.type_text` accepts reviewed text (up to 4 KiB) and an exact accessible entry name for a declared Firefox or LibreOffice Writer target. It requires both `ui.observe` and `ui.type_text` capabilities and policies; text entry remains disabled by default. The runtime scans only the active window, skips Firefox page content, and proceeds only for one visible, enabled, sensitive, single-line editable entry with the exact name and no existing text. It uses the accessibility text interface, verifies an exact readback, and never retries; controls, multiline content, duplicate names, truncated trees, and non-empty fields are refused. This narrow capability does not enable form submission, arbitrary web-page interaction, or document editing.

**Implemented additional slices:** `window_title_matches` verifies an exact, bounded title from the selected Firefox or LibreOffice Writer active window. The manifest must declare the target and `ui.observe`; the check requires the `ui.observe` policy and separate observation consent in `ask` mode. The actual title is not included in the verification result. `url_origin_matches` compares the scheme, host, and effective port of the task URL with Firefox's bounded address-bar value, ignoring path, query, and fragment; it requires `url_ref: task.url`, a declared Firefox application, and `ui.observe` authorization. Browser-navigation skills still require exact URL verification. `document_text_contains` checks a reviewed phrase against one uniquely identified active LibreOffice Writer document-text node, with a 512-character phrase limit, a 64 Ki-character document read limit, bounded accessibility traversal, and `ui.observe` policy plus separate consent. The result exposes only match status; ambiguous, unavailable, oversized, or truncated text is not treated as verified.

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

**Implemented initial slices:** Opt-in navigation history is disabled by default and records both direct Firefox navigation and saved-skill runs. It stores only the run source, optional skill ID/version, timestamp, and outcome; excludes task text, URLs, and observed UI content; retains at most 100 entries; supports configurable age-based retention; and provides CLI status, list, enable/disable, and user-confirmed clear operations. The local skill registry keeps installed versions immutable and supports explicit activation and rollback between versions. Semantic memory, history for other task types, and automated skill correction remain future work.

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

**Implemented initial slices:** MCP server registration, tool discovery, and policy-gated tool calls are implemented for `stdio` and HTTP(S) transports. Voice settings and flags are configurable, but speech recognition, audio capture, speech playback, and the user-facing listening/speaking flow remain future work. Broader platform/application compatibility coverage is also not yet demonstrated.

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

## Desktop dashboard and ambient interface delivery

This cross-cutting implementation track translates the [technical design proposal](./ForgeOS_Technical_Design_Document.md) and its [desktop dashboard](./ForgeOS%20AI%20Desktop%20Dashboard.png) and [futuristic dashboard](./ForgeOS%20Futuristic%20AI%20Dashboard.png) concepts into incremental work. The concepts are visual references, not evidence of existing functionality: the repository remains CLI-first, and the background service, UI IPC, Tauri dashboard, and ambient interface are not implemented. The metrics, memory counts, model status, and cloud-learning state shown in the images are illustrative and must never be presented as live product data without a real, authorized source.

### Stage 1 — Runtime service and UI contract

- Build on Phase 1's task lifecycle and Phase 2's application interfaces: move task ownership, policy enforcement, memory access, and execution out of any UI process and into a user-session background service.
- Define versioned, schema-validated IPC for task submission, status/events, cancellation, approvals, health, and UI navigation. Authenticate local clients and restrict access to the current user; do not expose an unauthenticated network listener.
- Keep task execution alive when a dashboard window closes; closing the UI must not implicitly cancel a task. Provide explicit cancellation and graceful service shutdown.

**Exit criteria:** the CLI and a prototype UI can use the same local service contract; authorization remains runtime-enforced; unauthorized or malformed IPC is rejected; and an active task remains observable and controllable after the UI closes and reopens.

### Stage 2 — Ambient interaction and voice

- After the runtime/service contract is stable, implement the compact overlay and optional tray/shortcut entry points where supported by the target desktop environment. Follow the technical design's voice lifecycle, with distinct idle, listening, transcription, planning, approval, execution, verification, speaking, cancellation, error, and completion states.
- Provide text input as a first-class fallback, an editable transcript where speech recognition is used, and immediate, visible stop/mute/cancel and interrupt controls. Sensitive-action approval remains explicit and independent of wake-word detection.
- Keep wake detection and supported speech processing local by default, request microphone permission explicitly, retain no raw audio by default, and report unavailable platform/audio features honestly. Reduce animation and resource use while idle or hidden.

**Exit criteria:** users can tell when audio capture is active, stop it immediately, switch to typing, inspect task progress and approvals, and distinguish verified results from uncertain or failed outcomes; voice can be disabled independently of desktop action permissions.

### Stage 3 — Text-first Tauri control center

- Build the Tauri control center with Home task entry, service/model readiness, recent activity, and a Tasks view for active and historical runs.
- Show the reviewed plan, current step, progress, approval requests, cancellation, final outcome, and verification evidence. Distinguish verified success, partial completion, decline, and failure; never display an attempted action as a confirmed result.
- Make UI state a view of the runtime rather than a second source of task or policy state. Show unavailable or unsupported capabilities explicitly instead of rendering simulated status.

**Exit criteria:** a user can submit a text task, inspect and approve or decline requested actions, follow progress, cancel it, and see an accurate final result through the UI while the CLI continues to work.

### Stage 4 — Data-backed control-center sections

- Add Skills, Memory, Learning, System, and Settings sections incrementally, backed by existing or separately implemented runtime APIs: skill versions/capabilities and tests; inspectable, searchable, correctable, and deletable local memory; learning and contribution status; model/integration/health diagnostics; and privacy, permission, voice, and update settings.
- Keep private local memory, eligible contribution evidence, and shared skill releases visibly distinct. Contribution remains off unless explicitly enabled; provide preview, pending-queue controls, and clear/stop controls before any upload capability is exposed.
- Display CPU/RAM, model health, counts, success rates, and other dashboard summaries only when measured and defined. Identify unavailable, stale, or unsupported measurements; do not invent values or imply that mockup examples are current statistics.

**Exit criteria:** each displayed item has an identified data source and privacy scope; memory actions honor retention/deletion policy; contribution controls reflect actual policy and queue state; and unsupported functions cannot be mistaken for available controls.

### Stage 5 — Integration, accessibility, and release validation

- Apply the concepts' visual direction as a theme, not a substitute for usability: keyboard navigation, accessible labels and contrast, status icons/text in addition to color, and reduced-motion behavior are required.
- Test service/UI continuity, permission-denial and cancellation flows, stale/disconnected service states, screen-reader/keyboard use, scaling/localization, and supported Linux desktop environments. Add platform-specific tray, shortcut, and overlay support only where validated.
- Track false-success rate, cancellation latency, idle resource use, UI/service disconnects, and privacy-policy violations without collecting unnecessary personal content.

**Exit criteria:** the UI reports runtime truth through supported IPC, safety-critical flows pass integration and accessibility checks, unsupported platform features are documented, and all dashboard metrics can be traced to privacy-reviewed sources.

**Current status:** this delivery track is planned only. Existing CLI capabilities and settings are described in the phases above; they do not imply that the proposed service, dashboard sections, voice experience, or mockup widgets are available.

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
