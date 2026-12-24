# ForgeOS Technical Design Document

**Document status:** Architecture proposal\
**Version:** 1.0\
**Date:** 23 December 2026\
**Product:** ForgeOS --- local-first, cross-platform desktop AI agent

> **Status (24 December 2026):** The product vision and phase order in
> [mission.md](./mission.md) and [roadmap.md](./roadmap.md) take
> precedence; see [techstack.md](./techstack.md) for the current stack.
> This document remains the detailed reference for voice, IPC, UI,
> memory, security, and cloud learning.

------------------------------------------------------------------------

## 1. Executive Summary

ForgeOS is a desktop AI agent designed to let users operate their
computers through natural language, voice, and reusable skills. Its
primary interaction model is ambient: the user invokes ForgeOS with a
configurable wake phrase (proposed default: **"Hey Forge"**), interacts
through a lightweight animated waveform/particle interface, and can
optionally open the full control-center UI by voice, keyboard shortcut,
or system tray.

ForgeOS is local-first. Local inference, private memory, task execution,
and skill use should remain functional without cloud connectivity
wherever supported by the installed models and platform integrations.
Cloud services are optional and must not be required for the basic
voice/text interaction loop.

The product also supports optional cross-machine learning. Users can
choose to keep experience data local or explicitly enable contribution
of sanitized execution evidence. Shared skill updates follow a staged
release process, with evaluation, signed artifacts, compatibility
checks, monitoring, and rollback.

### Product principles

1.  **Ambient, not intrusive:** interaction should not require opening a
    window.
2.  **Local-first:** private memory and default execution remain on the
    user's device.
3.  **Explicit control:** users can stop listening, interrupt speech,
    cancel tasks, and manage permissions.
4.  **Verified execution:** the agent must distinguish attempted actions
    from confirmed outcomes.
5.  **Skills are governed capabilities:** reusable procedures are
    versioned, permissioned, tested, and reviewable.
6.  **Learning is evidence-based:** an execution trace is not
    automatically a trusted lesson.
7.  **Cloud learning is optional:** contribution is disabled by default;
    downloading approved skill updates does not require contributing
    data.
8.  **Cross-platform by design:** OS-specific desktop capabilities sit
    behind platform adapters.

## 2. Scope

### In scope

-   Rust-based agent runtime and background service.
-   CLI-first development path, followed by a Tauri desktop UI.
-   Local wake-word detection and voice-session management.
-   Local/offline-capable speech-to-text and text-to-speech
    integrations.
-   Ambient overlay with listening, thinking, speaking, executing, and
    approval states.
-   Full control center with Tasks, Skills, Memory, Learning, System,
    and Settings sections.
-   Typed skill manifests, permission checks, execution verification,
    and audit records.
-   Local memory persistence.
-   Optional cloud contribution of privacy-filtered experience records.
-   Cloud skill registry, staged rollout, signature validation, and
    rollback.
-   Linux, Windows, and macOS adapter architecture.

### Out of scope for the initial release

-   Automatic retraining of model weights.
-   Unrestricted autonomous modification of trusted skills.
-   Uploading raw microphone streams, screenshots, keystroke histories,
    or user documents as default telemetry.
-   Cloud-required voice interaction.
-   Unattended execution of high-risk actions without appropriate
    authorization.
-   Assuming identical desktop automation capabilities across all
    operating systems and desktop environments.

## 3. High-Level Architecture

``` mermaid
flowchart TB
    subgraph OS["Desktop Operating System"]
        MIC[Microphone]
        TRAY[Tray / Dock / Global Shortcut]
        DESKTOP[Desktop Automation Adapter]
    end

    subgraph LOCAL["ForgeOS Local Runtime"]
        WAKE[Wake-Word Detector]
        SESSION[Voice Session Manager]
        STT[Speech-to-Text]
        CORE[Rust Agent Runtime]
        SKILLS[Skill Registry and Dispatcher]
        MEMORY[Local Memory Store]
        VERIFY[Action Verification]
        TTS[Text-to-Speech]
        AMBIENT[Ambient Overlay]
        UI[Control Center]
        POLICY[Permission and Safety Policy]
    end

    MIC --> WAKE
    WAKE --> SESSION
    SESSION --> STT
    STT --> CORE
    CORE <--> MEMORY
    CORE --> SKILLS
    SKILLS --> POLICY
    POLICY --> DESKTOP
    DESKTOP --> VERIFY
    VERIFY --> CORE
    CORE --> TTS
    TTS --> AMBIENT
    SESSION --> AMBIENT
    TRAY --> UI
    CORE <--> UI
    CORE --> CLOUDOPT[Optional Cloud Client]
```

The local runtime owns task execution and policy enforcement. The UI is
a client of the runtime, not the owner of the agent lifecycle. Closing
the dashboard must not terminate the background service or silently
cancel an active task.

### Main components

  -----------------------------------------------------------------------
  Component                           Responsibility
  ----------------------------------- -----------------------------------
  ForgeOS Core                        Task lifecycle, planning, tool
                                      routing, skill dispatch, policy
                                      checks, verification

  ForgeOS Listener                    Local wake-word detection and
                                      microphone activation policy

  ForgeOS Voice                       Voice session state, STT/TTS
                                      provider adapters, interruption and
                                      timeout handling

  ForgeOS Ambient                     Small floating overlay and animated
                                      waveform/particle state

  ForgeOS Control Center              Full dashboard for tasks, skills,
                                      memory, learning, settings, and
                                      diagnostics

  Skill Runtime                       Validates skill manifests, resolves
                                      dependencies, enforces declared
                                      capabilities

  Memory Manager                      Stores and retrieves working,
                                      episodic, semantic, and
                                      user-approved procedural knowledge

  Desktop Adapter                     OS-specific accessibility, input,
                                      window, screenshot, and
                                      application-launch operations

  Cloud Learning Client               Optional contribution queue,
                                      consent enforcement, upload, update
                                      checks

  Cloud Learning Service              Ingestion, aggregation, candidate
                                      evaluation, signed skill releases,
                                      staged rollout
  -----------------------------------------------------------------------

## 4. Primary Interaction Model

### 4.1 Voice lifecycle

Proposed default wake phrase: **"Hey Forge"**. Wake phrase should be
configurable if the chosen wake-word engine supports custom models or
phrases.

``` mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> WakeDetected: Wake phrase
    WakeDetected --> Listening: Start voice capture
    Listening --> Transcribing: User stops speaking
    Transcribing --> Planning: Transcript accepted
    Planning --> Executing: Policy permits
    Planning --> AwaitingApproval: Sensitive action
    AwaitingApproval --> Executing: User approves
    AwaitingApproval --> Listening: User declines / revises
    Executing --> Verifying: Action completed
    Verifying --> Speaking: Result ready
    Speaking --> Listening: Follow-up session
    Speaking --> Idle: Session timeout / dismiss
    Listening --> Idle: Cancel / timeout
    Executing --> Cancelled: User interrupts
    Cancelled --> Idle
```

### 4.2 Ambient UI states

  -----------------------------------------------------------------------
  State                   Visual behavior         Controls
  ----------------------- ----------------------- -----------------------
  Idle                    Hidden or small tray    Open UI, mute/unmute,
                          indicator; no prominent settings
                          animation               

  Wake detected           Brief glow or expansion Cancel

  Listening               Blue/cyan waveform      Stop, mute, switch to
                          reacts to microphone    typing
                          input                   

  Transcribing            Brief progress          Edit, submit, cancel
                          animation and editable  
                          transcript              

  Thinking                Indigo/blue particles   Cancel, open task
                          converge or rotate      details

  Speaking                Waveform reacts to      Interrupt, pause,
                          synthesized speech      repeat

  Executing               Task progress and       Cancel, inspect plan
                          concise action status   

  Awaiting approval       High-contrast approval  Approve, reject, edit
                          prompt with action      request
                          details                 

  Error/recovery          Amber for recoverable   Retry, inspect, stop
                          issue, red for critical 
                          issue                   

  Complete                Brief success animation Follow-up, dismiss,
                          and concise summary     open dashboard
  -----------------------------------------------------------------------

Color must not be the only status indicator. Use labels, icons, and
accessible contrast. Voice capture must have a clear visible indicator
and immediate stop/mute controls.

### 4.3 Example interactions

-   "Hey Forge, organize my Downloads folder by file type."
-   "Hey Forge, what are you working on?"
-   "Hey Forge, open your dashboard."
-   "Hey Forge, show me the current task."
-   "Hey Forge, open the skills manager."
-   "Hey Forge, stop."
-   "Hey Forge, switch to typing."

For ambiguous or high-impact requests, ForgeOS should ask clarifying
questions or request approval rather than guessing.

## 5. UI and Visual Design

### 5.1 Information architecture

-   **Home:** status summary, quick task entry, recent activity, model
    status.
-   **Tasks:** active and historical tasks, plan, progress, action
    details, verification evidence, cancellation.
-   **Skills:** installed skills, versions, capabilities, permissions,
    tests, updates.
-   **Memory:** local facts and experiences, search, edit, delete,
    retention controls.
-   **Learning:** local/cloud learning status, contribution policy,
    pending evidence, shared skill updates, rollout details.
-   **System:** model health, CPU/RAM, integrations, logs, platform
    capability status.
-   **Settings:** wake phrase, microphone, STT/TTS, model providers,
    privacy, shortcuts, permissions, update behavior.
-   **Ambient overlay:** minimal voice/text interaction, transcript,
    waveform/particles, stop and interrupt controls.

### 5.2 Visual tokens

Recommended initial dark palette:

  -----------------------------------------------------------------------
  Token                   Hex                     Usage
  ----------------------- ----------------------- -----------------------
  Primary blue            `#0EA5FF`               Main actions, active
                                                  navigation, voice
                                                  interaction

  Electric indigo         `#6366F1`               Secondary accent,
                                                  thinking state

  Success green           `#10B981`               Verified success and
                                                  healthy status

  Warning amber           `#F59E0B`               Pending approval and
                                                  recoverable errors

  Danger red              `#EF4444`               Critical errors and
                                                  destructive-action
                                                  warnings

  Background              `#0B1020`               Main application
                                                  background

  Surface                 `#111827`               Cards and panels

  Border                  `#1F2937`               Dividers and outlines

  Text primary            `#F8FAFC`               Main text

  Text secondary          `#94A3B8`               Supporting text
  -----------------------------------------------------------------------

Design direction: premium, futuristic, minimal geometric branding; dark
navy surfaces; restrained glow; clear typography; accessible contrast.
Avoid excessive animation or constant GPU usage when the overlay is
hidden.

## 6. Runtime and IPC

The background service must own the agent lifecycle independently of the
UI.

### Requirements

-   Start at user login only when the user enables it.
-   Expose a local IPC interface to the ambient UI, control center, and
    CLI.
-   Authenticate local clients and restrict IPC to the current user.
-   Validate all IPC messages against a versioned schema.
-   Never expose an unauthenticated network listener for local control.
-   Keep task execution, memory, and safety policy in the runtime rather
    than in frontend JavaScript.
-   Provide health checks, structured logs, graceful shutdown, and
    cancellation tokens.
-   Closing a UI window must not cancel a task unless the user
    explicitly chooses to stop it.

Possible initial IPC options include a Unix domain socket on Linux/macOS
and a named pipe on Windows. A localhost HTTP interface can be used
during development if access is authenticated and the listener is
tightly bound, but it should not be exposed to the LAN.

Example message envelope:

``` json
{
  "protocol_version": 1,
  "request_id": "uuid",
  "kind": "task.submit",
  "payload": {
    "text": "Organize my Downloads folder by file type"
  }
}
```

Define explicit messages for `voice.session.start`,
`voice.session.stop`, `task.submit`, `task.cancel`, `task.status`,
`ui.open`, `memory.search`, and `skill.update.check`. This is an
illustrative envelope; exact schemas should be versioned and validated.

## 7. Voice Subsystem

### 7.1 Pipeline

1.  Microphone input is processed by the local wake-word detector.
2.  Wake detection starts a voice session and makes capture state
    visible.
3.  Speech-to-text produces a transcript.
4.  The transcript is passed to the Rust runtime as a user request.
5.  The runtime plans, checks permissions, and executes actions.
6.  Text-to-speech generates a response.
7.  The ambient UI displays the current state and supports interruption.
8.  The session returns to idle after timeout, dismissal, or
    cancellation.

### 7.2 Provider interfaces

Define traits rather than coupling the runtime to a single speech
engine:

``` rust
pub trait WakeWordDetector {
    fn start(&mut self) -> anyhow::Result<()>;
    fn stop(&mut self) -> anyhow::Result<()>;
}

pub trait SpeechToText {
    async fn transcribe(&self, audio: AudioInput)
        -> anyhow::Result<Transcript>;
}

pub trait TextToSpeech {
    async fn synthesize(&self, text: &str)
        -> anyhow::Result<AudioOutput>;
}
```

These signatures are conceptual; actual implementations should account
for streaming audio, cancellation, audio-device errors, and
`Send`/`Sync` requirements.

### 7.3 Voice safety and privacy

-   Wake-word detection should be local by default.
-   Do not stream ambient microphone audio to a cloud service before
    activation.
-   Make recording/session status visible.
-   Support mute, stop, and cancel controls.
-   Avoid retaining raw audio by default.
-   Provide a text-only fallback if microphone permission or the audio
    device is unavailable.
-   Confirm sensitive actions using a suitable explicit confirmation
    step; a wake phrase alone is not sufficient authorization.
-   Handle false wake activations and speech-recognition uncertainty
    gracefully.

### 7.4 Platform considerations

Wake-word accuracy, microphone access, audio-device behavior, global
shortcuts, and overlay support vary by OS. Linux Wayland environments
can restrict global input capture and window behavior. Implement
capability detection and report unavailable features rather than
promising identical behavior on all desktop environments.

## 8. Agent Runtime and Skill System

### 8.1 Execution loop

The runtime should follow a bounded loop:

1.  Interpret the user request.
2.  Retrieve relevant memory and skill metadata.
3.  Build a plan with explicit steps and expected outcomes.
4.  Check required capabilities and authorization.
5.  Execute one action at a time.
6.  Observe application state.
7.  Verify the action result.
8.  Retry or recover within configured limits.
9.  Report verified results and record a structured outcome.

The model may propose actions, but the runtime must enforce permissions
and policy independently of model output.

### 8.2 Skill manifest

A skill should have a stable ID, immutable version, declared
inputs/outputs, capabilities, platform constraints, dependencies, tests,
and provenance.

Example:

``` yaml
skill_id: filesystem.organize-by-type
version: 1.0.0
description: Organize approved files into type-based folders
platforms:
  - linux
  - windows
  - macos
capabilities:
  - filesystem.read
  - filesystem.write
risk_level: medium
inputs:
  target_directory:
    type: path
outputs:
  moved_files:
    type: integer
verification:
  - destination_files_exist
  - no_unexpected_overwrites
```

This is a conceptual example. The production manifest format must
specify path restrictions, symlink behavior, overwrite policy, dry-run
support, resource limits, and required approval levels.

### 8.3 Permission model

Use least privilege. A skill may only access declared capabilities, and
the runtime must validate those capabilities at invocation time.
Sensitive actions should be classified by risk and require appropriate
confirmation.

Suggested capability groups:

-   `filesystem.read`
-   `filesystem.write`
-   `process.launch`
-   `browser.control`
-   `desktop.input`
-   `desktop.capture`
-   `network.request`
-   `system.settings.read`
-   `system.settings.write`

Capabilities must be enforced by the runtime and OS integration layer,
not merely described in a prompt.

## 9. Memory Architecture

Separate these memory types:

  -----------------------------------------------------------------------
  Type                    Purpose                 Default storage
  ----------------------- ----------------------- -----------------------
  Working                 Current plan,           In-memory/session state
                          observations, pending   
                          steps                   

  Episodic                Prior task executions   SQLite
                          and outcomes            

  Semantic                Useful facts about      SQLite initially
                          environment and         
                          user-approved           
                          preferences             

  Procedural              Reusable task methods   Versioned skill
                                                  packages

  Learning evidence       Candidate lessons and   Local event store;
                          verified outcome        upload only under cloud
                          summaries               contribution policy
  -----------------------------------------------------------------------

Memory records should include provenance, scope, timestamps,
confidence/evidence information, and retention metadata. Avoid treating
confidence as a precise probability unless it has been calibrated.

Memory is untrusted data, not an authority source. Retrieved content
must not override safety policy. Provide commands and UI controls to
inspect, correct, and delete memory.

Suggested CLI:

``` text
forge memory list
forge memory search "export report"
forge memory show <id>
forge memory forget <id>
forge memory stats
```

## 10. Optional Cross-Machine Learning

### 10.1 Policy

Cloud experience contribution is **local-only by default**. Users must
explicitly enable sharing. Skill updates can be downloaded without
contributing personal execution data.

Keep three domains separate:

1.  Private local memory and user data.
2.  Sanitized execution evidence eligible for contribution.
3.  Shared, evaluated skill artifacts and release metadata.

### 10.2 Learning flow

1.  Collect a local execution result.
2.  Verify the task outcome using observable evidence where possible.
3.  Create a candidate lesson.
4.  Apply local privacy filters and contribution policy.
5.  Queue only permitted records.
6.  Upload through authenticated TLS when contribution is enabled.
7.  Validate schema, provenance, duplication, abuse signals, and
    retention policy.
8.  Aggregate evidence across environments.
9.  Propose a skill improvement.
10. Run tests and isolated evaluations.
11. Sign and publish the candidate.
12. Release to a small cohort, monitor, and expand gradually.
13. Halt or roll back if guardrails fail.

A client signature or authenticated identity proves limited provenance,
not the truth of the reported outcome. Cloud-side validation and
reproducible tests remain necessary.

### 10.3 Example experience record

``` json
{
  "event_id": "random-event-id",
  "skill_id": "browser.export-report",
  "skill_version": "1.2.0",
  "environment_class": {
    "os_family": "linux",
    "application_family": "browser"
  },
  "strategy_id": "wait-for-export-dialog",
  "outcome": "success",
  "verification_method": "file_exists_and_is_readable",
  "duration_ms": 4200,
  "recovery_count": 0,
  "schema_version": 1
}
```

This is illustrative. Avoid including raw prompts, file contents,
credentials, screenshots, arbitrary command output, or unrelated
application state in default contribution records. Even metadata can be
identifying and must be assessed by the privacy policy.

### 10.4 Cloud services

A future cloud deployment may contain:

-   Authenticated ingestion API.
-   Consent and contribution-policy enforcement.
-   Event validation and deduplication.
-   Aggregate evidence store.
-   Candidate skill builder.
-   Isolated evaluation workers.
-   Artifact registry.
-   Signing service.
-   Staged rollout controller.
-   Monitoring, audit, and revocation services.

Initial technology options: Rust/Axum API, PostgreSQL for metadata, a
worker process for asynchronous jobs, object storage for immutable
artifacts, and a dedicated protected signing service. Add a message
broker only when throughput or reliability needs justify it.

## 11. Skill Versioning, Staged Rollout, and Rollback

Skill artifacts should be immutable and versioned. A release manifest
should include:

-   Skill ID and semantic version.
-   Content hash.
-   Manifest/schema version.
-   Supported platforms and application versions.
-   Declared capabilities.
-   Dependencies.
-   Evaluation suite version and results.
-   Release channel.
-   Publisher identity and digital signature.

### Release stages

1.  **Candidate:** generated or proposed; not trusted.
2.  **Isolated evaluation:** functional, regression, security,
    compatibility, and permission tests.
3.  **Canary:** small opt-in cohort or internal test fleet.
4.  **Progressive rollout:** expand only after adequate sample sizes and
    guardrails pass.
5.  **Stable:** generally available for compatible installations.

Illustrative rollout percentages might be 1%, 10%, 50%, and 100%, but
actual gates should depend on cohort size, risk, observation window, and
uncertainty. A small installation base needs minimum sample counts
rather than percentage-only gates.

### Rollback

-   Keep the last known-good version locally.
-   Verify artifact signatures and hashes before activation.
-   Install a new version alongside the old one, then atomically switch
    the active version where feasible.
-   Run a local health check before marking it active.
-   Halt distribution on critical safety or security regressions.
-   Revoke compromised releases and stop future downloads.
-   Restore the previous version without requiring the cloud to be
    available.
-   Keep audit evidence for incident investigation.
-   Provide a local emergency disable control.

A signed package is not automatically safe. Its permissions and behavior
still need evaluation and runtime enforcement.

## 12. Security Model

### Threats and mitigations

  -----------------------------------------------------------------------
  Threat                              Mitigation
  ----------------------------------- -----------------------------------
  Malicious prompt injection in pages Treat retrieved content as
  or memory                           untrusted; separate data from
                                      policy; enforce runtime
                                      authorization

  Poisoned execution records          Provenance checks, deduplication,
                                      anomaly detection, robust
                                      aggregation, reproducible tests

  Malicious skill package             Signed artifacts, hash
                                      verification, capability manifests,
                                      sandboxing, evaluation, rollback

  Credential leakage                  Secret redaction, secret-store
                                      integration where needed, no
                                      secrets in ordinary memory or
                                      telemetry

  Unauthorized local IPC              Per-user socket/pipe permissions,
                                      client authentication, strict
                                      schemas

  Compromised signing key             Protected signing service, key
                                      rotation, revocation, separated
                                      roles

  Excessive agent permissions         Least privilege, task-specific
                                      authorization, explicit
                                      confirmation for sensitive actions

  Cloud outage                        Local execution, queued optional
                                      events, cached skills, local
                                      rollback

  False task success                  Independent verification, explicit
                                      uncertainty, false-success metrics

  Destructive automation              Dry-run where possible, scoped
                                      paths, confirmation, cancellation,
                                      audit trail
  -----------------------------------------------------------------------

Do not allow candidate skill updates to modify the release verifier,
disable their own tests, expand their own permissions, or change the
safety policy that governs them.

## 13. Rust Workspace Proposal

A possible workspace layout:

``` text
forgeos/
├── Cargo.toml
├── crates/
│   ├── forge-core/          # Task orchestration and runtime
│   ├── forge-protocol/      # Versioned IPC and event schemas
│   ├── forge-skills/        # Skill manifest, registry, dispatcher
│   ├── forge-policy/        # Permissions and safety enforcement
│   ├── forge-memory/        # SQLite persistence and retrieval
│   ├── forge-verify/        # Outcome verification primitives
│   ├── forge-voice/         # STT/TTS provider abstractions
│   ├── forge-wake/          # Wake-word detector integration
│   ├── forge-desktop/       # Cross-platform adapter traits
│   ├── forge-learning/      # Local evidence and contribution policy
│   ├── forge-cloud-client/  # Optional cloud APIs and update checks
│   ├── forge-cli/           # CLI entry point
│   └── forge-service/       # Background service entry point
├── apps/
│   └── forge-ui/            # Tauri ambient overlay and control center
├── skills/
│   └── examples/
├── tests/
│   ├── integration/
│   ├── security/
│   └── fixtures/
└── docs/
```

This is a proposed layout, not an existing codebase. Keep crates small
initially; split them only when ownership, testing, or dependency
boundaries benefit.

### Suggested core dependencies

Evaluate these choices during implementation rather than committing
blindly:

-   Tokio for asynchronous runtime.
-   Serde for structured data.
-   SQLx or rusqlite for SQLite, based on async and deployment needs.
-   `tracing` for structured logs.
-   `thiserror` and/or `anyhow` for error handling.
-   Axum for a future cloud API.
-   Tauri for the desktop UI.
-   A platform-appropriate wake-word, STT, TTS, and desktop automation
    integration selected after licensing and capability evaluation.

Model inference should run behind a provider interface. `llama.cpp` is a
local inference option, not the wake-word detector or a replacement for
deterministic policy enforcement.

## 14. Testing Strategy

### Unit tests

-   IPC schema validation.
-   Skill manifest validation.
-   Capability and policy decisions.
-   Memory retention and deletion.
-   Consent and upload queue rules.
-   Version comparison and signature verification.
-   State-machine transitions and cancellation.

### Integration tests

-   Wake phrase starts a voice session.
-   Stop/mute immediately ends capture.
-   Transcript is routed to the runtime.
-   Sensitive action requests trigger approval.
-   UI can open while a task is running.
-   Closing the UI does not terminate the service.
-   Task results are verified and reported accurately.
-   Cloud contribution remains disabled unless enabled.
-   An update is rejected when its signature or compatibility check
    fails.
-   Rollback works with network access disabled.

### Adversarial tests

-   Prompt injection embedded in webpage content or memory.
-   Malformed or oversized contribution records.
-   Replayed and duplicate events.
-   Skill requesting undeclared capabilities.
-   Malicious or tampered package.
-   False success reports.
-   Interrupted tasks and desktop automation timeouts.
-   Wake-word false activations and microphone permission denial.

### Platform test matrix

Test on supported versions of Linux, Windows, and macOS. Linux testing
must include the target desktop environment and relevant Wayland/X11
differences. Maintain an explicit feature matrix for global shortcuts,
overlays, screen capture, accessibility APIs, and input injection.

## 15. Observability and Success Metrics

Track operational metrics without collecting unnecessary personal
content.

  Metric                                      Purpose
  ------------------------------------------- -------------------------------------
  Wake-word false activation rate             User experience and privacy
  Wake-to-listening latency                   Responsiveness
  Speech recognition latency and error rate   Voice quality
  Time to first spoken response               Conversational responsiveness
  Verified task success rate                  Agent reliability
  False-success rate                          Verification quality
  Recovery success rate                       Resilience
  Cancellation latency                        User control
  Skill regression rate                       Release quality
  Rollback rate                               Deployment health
  Privacy-policy violation count              Contribution safety
  Resource usage while idle                   Battery, CPU, and memory efficiency

Establish baseline measurements before defining numeric targets.
Separate locally stored diagnostic data from optional cloud contribution
records.

## 16. Implementation Roadmap

### Phase 1 --- Core CLI and task execution

-   Rust workspace and configuration.
-   Runtime lifecycle and structured task state.
-   Local model provider interface.
-   Typed skill manifests and dispatcher.
-   Policy checks, cancellation, and verification.
-   SQLite memory and local audit records.

**Exit criteria:** a CLI task can invoke an approved skill, verify the
result, and record an inspectable outcome.

### Phase 2 --- Background service and IPC

-   Service lifecycle independent of UI.
-   Local authenticated IPC.
-   Health checks and structured logs.
-   Startup and shutdown policy.
-   UI-independent task continuity.

**Exit criteria:** the CLI can communicate with the service, and tasks
remain managed when the UI is closed.

### Phase 3 --- Voice and ambient overlay

-   Local wake-word detector.
-   STT/TTS adapters.
-   Voice session state machine.
-   Ambient waveform/particle overlay.
-   Text fallback, interruption, mute, and cancellation.
-   Microphone permission and status indicators.

**Exit criteria:** a user can wake ForgeOS, issue a request, hear a
response, and stop the session without opening the full dashboard.

### Phase 4 --- Control center

-   Tauri UI.
-   Home, Tasks, Skills, Memory, Learning, System, and Settings.
-   Voice command to open the dashboard or a relevant section.
-   Task progress and approval flows.
-   Accessibility and theme support.

**Exit criteria:** the UI can inspect and control the service without
owning its lifecycle.

### Phase 5 --- Local learning

-   Evidence-based lesson candidates.
-   Retrieval of relevant local experience.
-   Local evaluation harness.
-   Candidate skill improvements separate from stable skills.
-   Memory inspection and deletion controls.

**Exit criteria:** measured improvements on a repeatable test set
without weakening safety controls.

### Phase 6 --- Optional cloud contribution

-   Explicit opt-in.
-   Local filtering and preview.
-   Authenticated ingestion and schema validation.
-   Retention and deletion workflows.
-   Aggregation and abuse controls.

**Exit criteria:** permitted records can be contributed, audited, and
removed according to documented policy.

### Phase 7 --- Signed skills and staged rollout

-   Immutable artifact registry.
-   Protected signing and verification.
-   Isolated evaluation workers.
-   Canary rollout and guardrails.
-   Local known-good version and rollback.
-   Revocation and emergency stop.

**Exit criteria:** a candidate skill can be evaluated, released
gradually, and safely rolled back.

## 17. Initial Acceptance Criteria

The first useful end-to-end prototype should meet these criteria:

-   The Rust service runs independently of the dashboard.
-   A user can submit a task through CLI and receive a verified result.
-   Skill capabilities are checked by runtime policy.
-   Task execution can be cancelled.
-   Local memory is inspectable and deletable.
-   The wake-word listener can be disabled independently.
-   Voice capture has an obvious active indicator and immediate stop
    control.
-   The ambient interface supports voice and text.
-   The user can request that ForgeOS open the full UI.
-   The UI can show current task status without restarting the agent.
-   Cloud contribution is disabled by default.
-   A tampered or incompatible skill update is rejected.
-   A failed update can be rolled back without cloud connectivity.

## 18. Open Decisions

These decisions should be settled through small prototypes and tests:

1.  Which wake-word engine supports the desired wake phrase, platforms,
    latency, and license?
2.  Which local STT/TTS engines perform adequately on target hardware?
3.  Which Linux desktop environments are first-class targets?
4.  Which desktop automation APIs are available on each platform?
5.  What is the initial risk classification for skills and actions?
6.  What evidence is sufficient to verify each class of task?
7.  Which contribution record types can be enabled, and how will consent
    be represented?
8.  Who approves shared skill releases at each risk level?
9.  What retention and deletion policy applies to cloud experience data?
10. Which resource limits should govern idle listening, local inference,
    and background execution?

## 19. Recommended First Milestone

Build **ForgeOS Core + background service + a minimal IPC protocol**
before attempting the full ambient experience.

The first milestone should include one small, safe skill; structured
planning and execution; verification; cancellation; SQLite task history;
and a CLI that can inspect current status. Then add wake-word detection
and the ambient overlay on top of a stable runtime.

This order reduces the risk of coupling the agent's reliability to UI
behavior and creates a solid foundation for voice, desktop automation,
memory, and optional cloud learning.

------------------------------------------------------------------------

**Status note:** This document defines a proposed architecture and
implementation plan. Technology choices, APIs, security controls,
platform capabilities, and performance targets must be validated through
implementation and testing. It does not claim that these components have
already been implemented.
