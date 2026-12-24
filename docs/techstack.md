# ForgeOS Technical Stack

This is the implementation stack for ForgeOS: a local-first desktop agent that **uses skills to work on any task**. It loads applications, works through tasks with policy-gated tool primitives, and verifies the outcome. It builds on the existing Rust prototype, the OpenAI-compatible `llama.cpp` gateway in the [model integration guide](./model-integration.md), and the subsystem design in the [technical design document](./ForgeOS_Technical_Design_Document.md) (TDD).

Choices below separate what exists today from what is recommended next. They are architecture recommendations, not claims that every component is already implemented. Phase numbers refer to the [roadmap](./roadmap.md).

## Architecture at a glance

```mermaid
flowchart TB
    subgraph Entry["Entry points"]
        CLI[CLI]
        Voice["Voice: Hey Forge"]
        Overlay[Ambient overlay]
        CC["Control center (Tauri)"]
    end

    subgraph Service["ForgeOS service (Rust)"]
        IPC["Local IPC (authenticated)"]
        Core["Agent loop: Plan, Act, Verify, Learn"]
        SkillRT["Skill runtime: library, retrieval, recipes"]
        Policy["Policy engine: disabled / ask / auto"]
        Tools[Tool primitives]
        Verify[Verifier]
        Memory["Memory manager (SQLite)"]
        Models["Model providers"]
    end

    subgraph Adapters["Platform adapters"]
        Desktop["Desktop adapter: AT-SPI, later UIA / macOS AX"]
        Capture["Screen capture (opt-in)"]
        Ext["Browser / shell / files / MCP (later)"]
    end

    Entry --> IPC --> Core
    Core <--> SkillRT
    Core <--> Memory
    Core <--> Models
    Core --> Policy --> Tools
    Tools --> Desktop
    Tools --> Capture
    Tools --> Ext
    Desktop --> Apps[Desktop applications]
    Core --> Verify --> Desktop
    Models --> Llama["llama.cpp (local, default)"]
    Models -. explicit opt-in .-> CloudLLM[Cloud model providers]
    Core -. explicit opt-in .-> CloudLearn[Optional cloud learning and skill registry]
```

**The model proposes; the runtime disposes.** The model chooses which skill to follow and which action to take next. Deterministic Rust code validates every proposal, enforces policy and scope, executes it through an adapter, and checks the result. The model never gets unrestricted operating-system access.

## Components

| Area | Choice | Role | Status |
| --- | --- | --- | --- |
| Agent runtime | Rust, `tokio` | Agent loop, task lifecycle, budgets, cancellation | Prototype (plans, trace); loop in Phase 1 |
| Policy engine | Rust, `tool-policy.json` | Per-primitive `disabled` / `ask` / `auto`, scopes, risk levels | Implemented for current tools |
| Skill runtime | `SKILL.md` packages + v1 JSON recipes | Library, index, retrieval, progressive disclosure, recipe execution | v1 manifests, registry, retriever implemented; v2 in Phase 2 |
| Retrieval | Local embeddings (`all-minilm-l6-v2`) + keyword hybrid | Select relevant skills (and later memory) | Implemented |
| Model providers | Provider trait; local `llama.cpp` (OpenAI-compatible chat, tools, embeddings) by default | Reasoning, tool calling, structured output | Local client implemented |
| Cloud models (optional) | OpenAI-compatible or vendor APIs, user-configured | Harder reasoning when the user opts in | Phase 1 |
| Vision (optional) | Local multimodal model via `llama.cpp`, or a cloud VLM if allowed | Interpret screenshots for the fallback mode | Phase 3 |
| Desktop adapter | `atspi` crate (Linux) behind a `DesktopAdapter` trait | Launch/attach, snapshot, input, window checks | Narrow launch/observe/activate/type implemented |
| Screen capture | XDG Desktop Portal (Wayland) / X11, behind a trait | Opt-in screenshot fallback | Phase 3 |
| Verification | Rust read-only checks | URL, window title, document text, file, state checks | Partial |
| Persistence | Local JSON files today → SQLite (`rusqlite` or `SQLx`) | Memory, history, skill index, audit | Phase 6 |
| Service and IPC | User-session service; Unix domain socket (named pipe on Windows) | Runtime independent of the UI | Phase 5 |
| Voice | `WakeWordDetector` / `SpeechToText` / `TextToSpeech` traits, local engines | "Hey Forge", transcription, spoken replies | Settings only; Phase 8 |
| Ambient overlay and control center | Tauri | Overlay states and dashboard sections | Phase 8–9 |
| External tools | MCP over `stdio` / HTTP(S) | Third-party tools under policy | Implemented |
| Cloud learning (optional) | Rust/Axum API, PostgreSQL, object storage, protected signing service | Contribution ingestion, evaluation, signed skill releases | Phase 10 |

## Agent loop and runtime boundaries

The loop follows TDD §8.1, generalized for skill-guided work. Each stage corresponds to a visible step in the Agent Status panel:

| Stage | What happens | Agent Status |
| --- | --- | --- |
| Intake | Capture the request (text or transcript), scope, and constraints. Ask if it is ambiguous. | Planning task… |
| Skill selection | Retrieve candidate skills, check capabilities against policy, load the selected skill bodies. | Selecting skills… |
| Plan | The model drafts the approach and expected outcome from the skills and the observed state. | Planning task… |
| Act (repeat) | Observe → propose one tool call → validate schema → authorize (policy, scope, risk, approval) → execute → observe. | Executing actions… |
| Verify | Run skill- and task-derived checks independently of the model's claim. Replan or ask on failure. | Verifying results… |
| Report and learn | Report verified / partial / failed with evidence. Persist only what settings allow. Offer a skill draft. | Complete |

Every loop has a step budget, a time budget, and a token/cost budget, and a cancellation token is checked around every action. Model responses, skills, application text, web content, and memory are **untrusted inputs**. They cannot modify policy, grant capabilities, or redefine verified success.

## Skill package shape

A skill is a folder:

```text
skills/writer-basics/
├── SKILL.md            # frontmatter + instructions (required)
├── recipes/            # optional deterministic v1 JSON manifests
├── references/         # optional docs, shortcuts, menu maps
└── tests/              # evaluation tasks with expected outcomes
```

Example `SKILL.md` (frontmatter fields follow TDD §8.2):

```markdown
---
name: writer-basics
version: 1.0.0
description: Create, edit, format and save documents in LibreOffice Writer.
platforms: [linux]
applications: [libreoffice-writer]
capabilities: [app.launch, ui.snapshot, ui.click, ui.type, ui.key]
risk_level: medium
inputs:
  document_text: { type: string }
outputs:
  saved_path: { type: path }
dependencies: [desktop-app-basics]
tests: [tests/create-and-save.json]
provenance: { author: bundled, created: 2026-12-24 }
---

## When to use
Tasks that create or modify a text document in Writer.

## Procedure
1. Launch or attach to Writer; confirm the document window is focused.
2. ...

## Tips and pitfalls
- The Save dialog's file-name entry is labelled "File name".

## Success criteria
- `document_text_contains` the requested text; the file exists at `saved_path`.
```

Rules:

- Declared `capabilities` are an upper bound. The runtime grants their intersection with the user's policy.
- Versions are immutable. Changes to capabilities, risk level, or verification are reviewed as behavior changes.
- Recipes (v1 JSON manifests, see [skill format v1](./phase-0/skill-format.md)) remain the deterministic path for repeatable sub-procedures.

## Tool primitives and capability groups

Primitives map onto the TDD §8.3 capability groups. Defaults are conservative, and users change them per primitive.

| Primitive | Capability group | Default policy | Phase |
| --- | --- | --- | --- |
| `app.launch`, `app.attach` | `process.launch` | `ask` | 3 (launch exists) |
| `ui.snapshot` | `desktop.observe` | `ask` (per-session consent) | 3 (observe exists) |
| `ui.click`, `ui.type`, `ui.key`, `ui.scroll`, `ui.select`, `ui.focus` | `desktop.input` | `ask` | 3 (narrow activate/type exist) |
| `ui.screenshot` | `desktop.capture` | `disabled` | 3 |
| `recipe.run` | inherits recipe capabilities | per recipe | 2 |
| `browser.*` | `browser.control` | `ask` | 7 |
| `shell.run` | `process.launch` (sandboxed) | `disabled` | 7 |
| `fs.read`, `fs.write`, `fs.move` | `filesystem.read` / `filesystem.write` | `ask` | 7 (bounded workspace read/write exists) |
| `net.fetch`, `web.search` | `network.request` | `ask` | 7 |
| `mcp.call` | per server/tool | `ask` | Implemented |
| `settings.read` / `settings.write` | `system.settings.*` | `disabled` | Later |

Consequential, destructive, financial, account, permission, and externally visible actions require approval regardless of `auto`, unless the user explicitly overrides this for a specific primitive and scope.

## Desktop automation approach

- **Semantic first**: accessibility trees (AT-SPI on Linux, later UI Automation on Windows and the Accessibility API on macOS) and app APIs, not coordinate replay.
- `ui.snapshot` returns a bounded, redacted tree with stable element references. Actions target references, not free-form coordinates.
- **Vision fallback** only when it is enabled. It captures the target window only, is clearly indicated, and stays local unless a cloud vision model is explicitly allowed.
- Re-check the foreground app, target window, and element state before each action. Fail closed on unexpected state.
- Launch targets and arguments are constrained by the app catalog. Arbitrary model-generated commands are never run outside the sandboxed `shell.run` policy.
- Timeouts, bounded retries, cancellation, and no silent repeats of consequential actions.
- Wayland restricts global input and capture. Detect capabilities and report what is unavailable instead of promising parity.

## Model strategy

- A `ModelProvider` trait supports chat with tool calls, structured output, embeddings, and optional vision.
- **Local default**: `llama.cpp` with the model IDs from the [model integration guide](./model-integration.md), chosen by task and hardware. Benchmark before changing defaults.
- **Optional cloud**: a user-configured provider for harder reasoning. Each provider has an egress policy (what may be sent: task text, redacted snapshot, screenshots), a visible indicator when used, and per-task or global consent.
- Internal model calls are stateless where possible. Scratchpad reasoning stays separate from durable user-facing history.
- Every tool call is schema-validated before policy. Invalid output triggers a bounded re-ask, never a guess.

## Service and IPC

Following TDD §6:

- The user-session service owns tasks, policy, memory, and skills. UIs and the CLI are clients.
- Unix domain socket (named pipe on Windows) with per-user permissions and client authentication. No unauthenticated network listener. Localhost HTTP is for development only and must be authenticated and tightly bound.
- Versioned, schema-validated envelope:

```json
{
  "protocol_version": 1,
  "request_id": "uuid",
  "kind": "task.submit",
  "payload": { "text": "Open Writer and draft a cover letter from notes.txt" }
}
```

- Message kinds include `task.submit`, `task.status`, `task.cancel`, `task.approve`, `voice.session.start`, `voice.session.stop`, `ui.open`, `memory.search`, `skill.update.check`, and `health`.
- Closing a UI never cancels a task. Provide health checks, `tracing` logs, and graceful shutdown.

## Voice and ambient interface

Provider traits (conceptual, from TDD §7.2). Real implementations handle streaming, cancellation, device errors, and `Send`/`Sync`:

```rust
pub trait WakeWordDetector {
    fn start(&mut self) -> anyhow::Result<()>;
    fn stop(&mut self) -> anyhow::Result<()>;
}

pub trait SpeechToText {
    async fn transcribe(&self, audio: AudioInput) -> anyhow::Result<Transcript>;
}

pub trait TextToSpeech {
    async fn synthesize(&self, text: &str) -> anyhow::Result<AudioOutput>;
}
```

Voice session lifecycle:

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Listening: Wake phrase or push-to-talk
    Listening --> Transcribing: User stops speaking
    Transcribing --> Planning: Transcript accepted
    Planning --> Executing: Policy permits
    Planning --> AwaitingApproval: Sensitive action
    AwaitingApproval --> Executing: User approves
    AwaitingApproval --> Listening: User declines or revises
    Executing --> Verifying: Actions complete
    Verifying --> Speaking: Result ready
    Speaking --> Listening: Follow-up
    Speaking --> Idle: Timeout or dismiss
    Listening --> Idle: Cancel or timeout
    Executing --> Cancelled: User interrupts
    Cancelled --> Idle
```

Ambient overlay states: **idle** (hidden or tray dot), **wake** (brief glow), **listening** (cyan waveform; stop, mute, type), **transcribing** (editable transcript), **thinking** (indigo particles), **executing** (current step; cancel, inspect plan), **awaiting approval** (high-contrast prompt; approve, reject, edit), **speaking** (interrupt, repeat), **error** (amber recoverable / red critical), **complete** (brief summary).

Voice privacy: wake detection is local, no audio is streamed before activation, capture is visibly indicated, raw audio is not kept by default, text fallback is always available, and a wake phrase is never authorization.

## Control center and visual design

Sections (TDD §5.1, refined by the [desktop dashboard](./ForgeOS%20AI%20Desktop%20Dashboard.png) and [futuristic dashboard](./ForgeOS%20Futuristic%20AI%20Dashboard.png) mockups):

- **Home**: header "ForgeOS — Your intelligent desktop agent" with *Plan · Act · Verify · Learn*, a task box and voice orb, quick actions (e.g. open terminal, organize files, search the web, task history), recent activity with Success / Info / Updated / Recovered badges, the Agent Status panel, memory stats, system health, the local-model selector, and the cloud-learning toggle.
- **Tasks**, **Skills**, **Memory**, **Learning**, **System**, **Settings**, **About**, as described in the [roadmap](./roadmap.md) Phase 9.

Visual tokens (dark theme, TDD §5.2):

| Token | Hex | Usage |
| --- | --- | --- |
| Primary blue | `#0EA5FF` | Main actions, active navigation, voice |
| Electric indigo (accent) | `#6366F1` | Secondary accent, thinking state |
| Success green | `#10B981` | Verified success, healthy status |
| Warning amber | `#F59E0B` | Pending approval, recoverable errors |
| Danger red | `#EF4444` | Critical errors, destructive-action warnings |
| Background | `#0B1020` | App background |
| Surface | `#111827` | Cards and panels |
| Border | `#1F2937` | Dividers and outlines |
| Text primary | `#F8FAFC` | Main text |
| Text secondary | `#94A3B8` | Supporting text |

Design direction: premium, futuristic, minimal geometric branding, restrained glow, clear typography. Colour is never the only status signal. Keyboard navigation, screen-reader labels, accessible contrast, and reduced motion are required. Animation and GPU use drop when idle or hidden.

> **Data honesty:** mockup values (fact counts, success rates, CPU %, model names, greetings) are illustrative. The UI shows only measured values from identified sources and marks anything unavailable or stale.

## Memory and data handling

| Type | Purpose | Storage |
| --- | --- | --- |
| Working | Current plan, observations, pending steps | In memory, per session |
| Episodic | Past task runs and outcomes | SQLite |
| Semantic | User-approved facts and preferences | SQLite |
| Procedural | Reusable methods | Versioned skill packages |
| Learning evidence | Candidate lessons, verified outcome summaries | Local store; upload only under contribution policy |

- Records carry provenance, scope (user / app / session), timestamps, evidence, and retention metadata.
- `forge memory list | search | show | forget | stats` plus UI controls to inspect, correct, export, and delete.
- Keep secrets out of prompts, logs, memory, skills, and evidence.
- Add a dedicated vector store only when measured retrieval needs justify it.

## Optional cloud learning and skill distribution

Condensed from TDD §10–11:

- Three separate domains: private local data, sanitized contribution-eligible evidence, and shared signed skill artifacts.
- Contribution is off by default, with local filtering, preview, and a clearable queue. Uploads go over authenticated TLS.
- Pipeline: ingestion → validation and deduplication → aggregation → candidate skill → isolated evaluation → signing → canary → progressive rollout → stable.
- Release manifests contain the ID, semantic version, content hash, schema version, platforms, capabilities, dependencies, evaluation results, channel, and publisher signature.
- Client side: verify signature, hash, and compatibility; install side by side; switch atomically; run a local health check; keep the known-good version; support revocation, an emergency disable, and offline rollback.
- Candidate skills may never modify the verifier, disable their own tests, expand their own permissions, or change the policy that governs them.

## Security and reliability baseline

| Threat | Mitigation |
| --- | --- |
| Prompt injection via pages, app text, memory, **or skills** | Treat as untrusted data; separate data from policy; runtime authorization of every action |
| Model chooses a harmful action | Schema validation, primitive scopes, risk-based approval, budgets, audit trail |
| Malicious or tampered skill package | Capability ceilings, review, signatures and hashes, evaluation, rollback |
| Data leakage to cloud models | Egress policy, redaction, explicit opt-in, visible indicator |
| Poisoned execution records | Provenance, deduplication, anomaly detection, reproducible tests |
| Credential leakage | Redaction, secret store where needed, no secrets in memory or telemetry |
| Unauthorized local IPC | Per-user socket permissions, client auth, strict schemas |
| Compromised signing key | Protected signing service, rotation, revocation, separated roles |
| False task success | Independent verifier, explicit uncertainty, false-success metric |
| Destructive automation | Dry-run, scoped paths, confirmation, cancellation, no silent retries |
| Wake-word false activation | Local detection, visible capture state, immediate stop, no action without approval |
| Cloud outage | Local execution, cached skills, queued optional events, offline rollback |

## Rust layout

**Today** (single crate, `forgeos-agent-cli`): `cli.rs`, `config.rs`, `trace.rs`, `history.rs`, and modules `model/`, `planning/`, `policy/`, `skills/`, `desktop/`, `verification/`, `mcp/`, `voice/`, `storage/`. See [project structure](./architecture/project-structure.md).

**Target** (TDD §13; split only when boundaries benefit):

```text
crates/
├── forge-core/          # agent loop, task lifecycle      ← planning/, trace.rs
├── forge-protocol/      # versioned IPC + event schemas
├── forge-skills/        # SKILL.md, recipes, registry      ← skills/
├── forge-policy/        # permissions, risk, approvals     ← policy/
├── forge-tools/         # tool-primitive catalog + dispatch
├── forge-models/        # provider trait, llama.cpp, cloud ← model/
├── forge-memory/        # SQLite memory + retrieval        ← storage/, history.rs
├── forge-verify/        # verification checks              ← verification/
├── forge-desktop/       # adapter traits, AT-SPI backend   ← desktop/
├── forge-mcp/           # MCP client                       ← mcp/
├── forge-voice/, forge-wake/                               ← voice/
├── forge-learning/, forge-cloud-client/
├── forge-cli/, forge-service/
apps/forge-ui/           # Tauri overlay + control center
skills/                  # bundled starter skills
```

Core dependencies (evaluate as you go): `tokio`, `serde`/`serde_json`, `reqwest` (rustls), `clap`, `atspi`, `tracing`, `thiserror`/`anyhow`, `rusqlite` or `SQLx`, `tauri`, `axum` (cloud). Wake-word, STT/TTS, capture, and vision engines are chosen after licensing and capability evaluation. `llama.cpp` is an inference backend, not a wake-word detector or a substitute for deterministic policy.

## Testing strategy

- **Unit**: tool-call and skill schema validation, policy and risk decisions, budget and cancellation state machines, IPC schemas, memory retention and deletion, consent and upload rules, version and signature checks.
- **Integration**: an end-to-end agent loop on Firefox and Writer with generic primitives; approvals; cancellation mid-task; verifier accuracy; service survives UI close; wake → transcript → task; stop/mute ends capture; contribution stays off unless enabled; tampered update rejected; offline rollback.
- **Evaluation suite**: representative tasks, including unseen ones, measuring completion, false success, steps, and interventions. It gates skill and model changes.
- **Adversarial**: prompt injection in pages, app text, memory, and skills; skills requesting undeclared capabilities; malformed tool calls; tampered packages; false success claims; UI timeouts; wake false activations; microphone permission denied.
- **Platform matrix**: Linux DEs with Wayland/X11 first, then Windows and macOS. Track accessibility, capture, input injection, overlays, and global shortcuts per platform.

## Delivery order

1. Agent loop core, model-provider trait, validated tool calls, policy boundary *(Phase 1)*.
2. Skill system v2 with retrieval, progressive disclosure, and recipes *(Phase 2)*.
3. Generic AT-SPI desktop primitives and opt-in vision fallback *(Phase 3)*.
4. Independent verification and recovery *(Phase 4)*.
5. Background service and authenticated IPC *(Phase 5)*.
6. SQLite memory, skill drafting/refinement, evaluation suite *(Phase 6)*.
7. Browser, shell, files, network, MCP tools; more platforms *(Phase 7)*.
8. Voice and ambient overlay *(Phase 8)*, then the Tauri control center *(Phase 9)*.
9. Optional cloud learning and signed skill distribution *(Phase 10)*.

See the [roadmap](./roadmap.md) for phase exit criteria and the [mission](./mission.md) for product principles.
