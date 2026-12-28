# ForgeOS Roadmap

This roadmap turns the [mission](./mission.md) into a sequence of testable capabilities built around one idea: **an agent that uses skills to work on any task**, following the loop *Plan → Act → Verify → Learn*.

Each phase produces a useful, locally runnable increment. The order follows the [technical design document](./ForgeOS_Technical_Design_Document.md) (TDD) recommendation: build a reliable core, then a background service and IPC, and only then voice, the ambient overlay, and the control center. Cloud learning is a later, optional extension.

```mermaid
flowchart LR
    P0["0 Boundary"] --> P1["1 Agent loop"] --> P2["2 Skills v2"] --> P3["3 Desktop control"] --> P4["4 Verify and recover"]
    P4 --> P5["5 Service and IPC"] --> P6["6 Memory and learning"] --> P7["7 Broaden surfaces"]
    P5 --> P8["8 Voice and ambient"] --> P9["9 Control center"]
    P6 --> P10["10 Cloud learning (optional)"]
```

## Current state

The repository is a CLI-first Rust prototype (`forgeos-agent-cli`). Code that already exists is reused as the foundation for the phases below:

| Existing code / capability | Status today | Feeds phase |
| --- | --- | --- |
| Phase 0 specs: [platform scope](./phase-0/platform-scope.md), [permission model](./phase-0/permission-model.md), [skill format v1](./phase-0/skill-format.md), [threat model](./phase-0/threat-model.md) | Done | 0 |
| `model/` OpenAI-compatible `llama.cpp` client, `planning/` structured plans, `trace.rs`, `config.rs` | Implemented | 1 |
| `policy/` per-tool policies (`disabled` / `ask` / `auto`) in `tool-policy.json` | Implemented | 1, 3 |
| `skills/retriever.rs`: hybrid embedding + keyword skill retrieval | Implemented | 2 |
| `skills/manifest.rs`, `runner.rs`: strict v1 JSON manifests and a multi-step runner | Implemented | 2 (becomes the recipe engine) |
| `skills/registry.rs`: immutable installed versions, activation, rollback | Implemented | 2, 6 |
| `desktop/`: allow-listed `launch` (Firefox, Writer), consent-gated AT-SPI `observe`, `navigate <URL>` | Implemented (narrow) | 3 |
| `ui.activate` (exact-name button) and `ui.type_text` (exact-name empty entry) | Implemented (narrow, disabled by default) | 3 (seeds for generic primitives) |
| `verification/`: `url_exact_matches`, `url_origin_matches`, `window_title_matches`, `document_text_contains`, active-window readiness | Implemented | 4 |
| `run-task`: conservative browser-navigation task matching | Implemented (narrow) | 1, 2 (superseded by the agent loop) |
| `skills/teaching.rs`: bounded teach mode, redacted non-executable drafts | Implemented | 6 |
| `history.rs`: opt-in navigation/skill-run history with retention | Implemented | 6 |
| `workspace.read` / `workspace.write` (bounded, new files only) | Implemented | 7 |
| `mcp/`: MCP server registration, discovery, policy-gated `mcp.call` (stdio / HTTP) | Implemented | 7 |
| `voice/`: settings, provider traits, session state machine, ephemeral `pw-record`/`arecord` capture, `lfm3-audio-2b` STT/TTS adapters, and background `"Hey Forge"` wake loop | Implemented | 8 |
| Background service (`service serve`), authenticated UDS IPC, loopback Control Center UI (`apps/forge-ui/`), local memory (`memory/`), eval suite, and opt-in learning / signed releases (`learning/`) | Implemented | 5, 6, 9, 10 |

The current prototype's skills are **pre-authored workflows** run by narrow, hand-gated operations. The phases below generalize this into a skill-guided agent loop over generic tool primitives, keeping the same policy, consent, and verification guarantees.

---

## Phase 0 — Safe operating boundary *(done, amended)*

**Already delivered:** the Linux desktop profile and first applications, default-deny permission model, skill format v1 with JSON schema, and threat model (see [Phase 0](./phase-0/README.md)).

**Amendments for the new goal**

- Specify **skill format v2**: a `SKILL.md` package with frontmatter (`name`, `version`, `description`, `platforms`, `applications`, `capabilities`, `risk_level`, `inputs`, `outputs`, `dependencies`, `tests`, provenance), instruction sections, and optional resources. v1 JSON manifests become *recipes* callable from a skill.
- Specify the **tool-primitive catalog**: each primitive's parameters, scope, capability group, default policy, and audit fields.
- Define an initial **risk classification** for actions and skills (low / medium / high) and the approval each requires.
- Update the threat model for **model-chosen actions**, **prompt injection through skills, app content, and memory**, and **cloud-model data egress**.

**Exit criteria**

- A v2 skill and the primitive catalog validate against machine-readable schemas.
- Every new threat has a mitigation and a testable acceptance criterion.

## Phase 1 — Agent loop core

**Build**

- A bounded, tool-calling agent loop over the OpenAI-compatible API: observe → reason → propose one action → authorize → act → observe.
- Task states: `planning`, `selecting_skills`, `executing`, `awaiting_approval`, `verifying`, `verified`, `partial`, `failed`, `cancelled`.
- Step, wall-clock, and token/cost budgets. Cancellation checked before and during every action.
- A **model-provider trait**: local `llama.cpp` by default, plus optional user-configured cloud providers, each with an explicit data-egress policy.
- Strict validation of model tool calls (schema, known primitive, parameters within bounds) before policy evaluation.
- A structured, user-visible execution trace and a local audit record of every action, with sensitive content excluded.

**Exit criteria**

- A CLI task runs the loop end to end with a local model and no cloud access.
- Malformed, unknown, or out-of-policy tool calls are rejected and logged, and never executed.
- The user can cancel at any step, and the final state is reported accurately.

## Phase 2 — Skill system v2

**Build**

- A local skill library of `SKILL.md` packages, with an index of metadata and embeddings.
- Hybrid retrieval (reusing `skills/retriever.rs`) that selects a small set of skills for each task and shows which skills were selected and why.
- Progressive disclosure: only skill metadata goes into context at first, then the full body when a skill is selected, then resources and recipes on demand.
- Capability check: a skill can only be used if its declared capabilities are a subset of what the user's policy allows. It never expands them.
- v1 JSON manifests run as deterministic **recipes** (reusing `runner.rs`) that a skill or the agent can invoke.
- Bundled starter skills: *operate a desktop app via accessibility*, *Firefox basics*, *LibreOffice Writer basics*.
- CLI: `skills list | show | validate | install | activate | rollback`, building on the existing registry commands.

**Exit criteria**

- For a representative task set, the right skills are retrieved and loaded, and irrelevant ones are not.
- A skill declaring capabilities beyond the policy is refused with a clear reason.
- Skills can be inspected, versioned, activated, and rolled back locally.

## Phase 3 — Generic desktop app control

**Build**

- An application catalog with validated launch targets, plus **attach to a running app**. No arbitrary model-generated commands.
- `ui.snapshot`: a bounded, redacted accessibility tree of the target window, with stable element references for the model.
- Generic primitives that act on element references: `ui.click`, `ui.type`, `ui.key`, `ui.scroll`, `ui.select`, `ui.focus`. These generalize the existing exact-name `ui.activate` / `ui.type_text`.
- Foreground and target-window re-checks before every action. Timeouts, bounded retries, and fail-closed handling of unexpected state.
- An **opt-in vision fallback**: `ui.screenshot` of the target window, interpreted by a local (or explicitly allowed cloud) vision model, for apps with poor accessibility.
- A per-primitive policy in `tool-policy.json`. Input and capture primitives default to `ask`.

**Exit criteria**

- Without a skill written for that exact task, the agent completes multi-step tasks in Firefox and LibreOffice Writer through generic primitives.
- Actions outside the target window, or against stale element references, are refused.
- Vision fallback is off by default, clearly indicated when on, and never sends screenshots to the cloud without explicit opt-in.

## Phase 4 — Verification and recovery

**Build**

- Success criteria come from the skill (`verification` / *Success criteria*) and the task. The runtime evaluates them with read-only checks, reusing and extending `verification/`.
- A **verifier step that runs separately from the actor**: it re-observes the app state and does not rely on the model's own claim of success.
- Replanning after failed actions or checks, within budgets. **Stop and ask** when the interface differs materially from what the skill expects.
- Every task ends as *verified success*, *partial completion*, or a *specific failure* with evidence.

**Exit criteria**

- False-success rate is measured on an evaluation task set, and no task is reported verified without passing checks.
- Recovery from common UI timeouts and unexpected dialogs is demonstrated.
- Destructive or externally visible actions are never repeated silently during recovery.

## Phase 5 — Background service and IPC

**Build** (TDD §6)

- A user-session background service that owns task execution, policy, memory, and skills. It starts at login only if the user enables it.
- Local IPC over a Unix domain socket (named pipe on Windows later), restricted to the current user, with authenticated clients and a versioned, schema-validated message envelope.
- Messages: `task.submit`, `task.status`, `task.cancel`, `task.approve`, `voice.session.start` / `stop`, `ui.open`, `memory.search`, `skill.update.check`, `health`.
- Health checks, structured logs (`tracing`), graceful shutdown, cancellation tokens.
- The CLI becomes an IPC client. Tasks keep running when a client disconnects.

**Exit criteria**

- The CLI and a prototype client use the same service contract.
- Unauthorized or malformed IPC is rejected, and no unauthenticated network listener exists.
- An active task stays observable and controllable after the client closes and reopens.

## Phase 6 — Memory, learning, and skill authoring

**Build** (TDD §9, §16 Phase 5)

- SQLite-backed memory types: **working** (session), **episodic** (task runs and outcomes), **semantic** (facts and preferences the user approved), **procedural** (skills), **learning evidence** (candidate lessons). Each record carries provenance, scope, timestamps, and retention.
- `forge memory list | search | show | forget | stats`. Memory is untrusted data and never an authority.
- **Draft skills from verified runs**: the user reviews, edits, and saves them as a new version, and they are never auto-activated.
- Refine skills after failures, preserving the previous version (reusing the registry's rollback).
- Teach mode (existing `skills/teaching.rs`) as an optional input to drafting.
- A repeatable **evaluation suite** (success, recovery, UI changes, permission denial, prompt injection) that gates skill changes.
- Extend opt-in history from navigation to all task types.

**Exit criteria**

- The user can inspect and delete memory and history, and revert any skill version.
- Skill changes only activate after passing evaluation without weakening safety checks.
- Measured improvement on the repeatable task set.

## Phase 7 — Broaden surfaces and platforms

**Build**

- **Browser control**: page interaction via the DevTools protocol (`browser.*`), with page content treated as untrusted.
- **Sandboxed shell**: `shell.run` with allow-listed commands or a sandbox, working-directory scope, timeouts, and `ask` by default.
- **Files**: `fs.read`, `fs.write`, `fs.move` with path scopes, no symlink escape, an overwrite policy, and dry-run (extending `workspace.read/write`).
- **Network fetch / web search**: read-only, with sources shown and no private context sent.
- **MCP**: the existing policy-gated `mcp.call` exposed to the agent loop as tools.
- More Linux apps and desktop environments (Wayland/X11 matrix), then **Windows (UI Automation)** and **macOS (Accessibility API)** adapters behind the same desktop trait.
- Published compatibility metadata. A skill is offered only where its requirements are met.

**Exit criteria**

- Each surface and platform has its own execution and verification test coverage.
- Every new primitive is policy-gated, scoped, audited, and off or `ask` by default.

## Phase 8 — Voice and ambient overlay

**Build** (TDD §4, §7)

- A local wake-word detector (default phrase **"Hey Forge"**, configurable), plus push-to-talk as an alternative.
- `WakeWordDetector`, `SpeechToText`, `TextToSpeech` provider traits, with local engines selected after licensing and hardware evaluation.
- A voice session state machine: idle → wake → listening → transcribing → planning → awaiting approval / executing → verifying → speaking → idle / cancelled.
- An ambient overlay (waveform/particles) with distinct listening, thinking, speaking, executing, approval, error, and complete states. Colour is never the only indicator.
- An editable transcript, text fallback, and immediate stop, mute, and interrupt controls.
- Explicit microphone permission, no audio streamed before wake, and no raw audio kept by default.

**Exit criteria**

- A user can wake ForgeOS, give a task, hear a response, and stop the session without opening the dashboard.
- Voice can be disabled independently of desktop action permissions, and sensitive actions still require explicit approval.
- Unavailable platform audio or overlay features are reported honestly.

**Implemented slice:** `voice/pipeline.rs` and `service/server.rs` implement `WakeWordDetector`/`SpeechToText`/`TextToSpeech` traits, `VoiceSessionMachine` + `AmbientOverlayState`, ephemeral `pw-record`/`arecord` microphone capture (deleted immediately after transcription, zero raw audio retained), `lfm3-audio-2b` gateway STT (`/v1/audio/transcriptions`) and TTS (`/v1/audio/speech`) adapters with local TTS fallback, a background `"Hey Forge"` wake-word loop inside `forgeos service serve` (active only when `wake_enabled && stt_enabled && !muted`), UI push-to-talk with editable transcript population, live Voice Settings toggles in the Control Center, and the standalone **Ambient Overlay** (`apps/forge-ui/dist/overlay.html`, `overlay.css`, `overlay.js`, served at `/overlay` by `ui_bridge.rs` and configured as the frameless always-on-top `ambient-overlay` window in `tauri.conf.json`) with distinct listening waveform, thinking orbital particles, approval card, editable transcript/text fallback, and immediate stop/mute/interrupt controls. Dedicated offline wake-word DSP engines (`openWakeWord` ONNX) remain a future enhancement.

## Phase 9 — Control center (Tauri)

**Build** (TDD §5, [desktop dashboard](./ForgeOS%20AI%20Desktop%20Dashboard.png), [futuristic dashboard](./ForgeOS%20Futuristic%20AI%20Dashboard.png))

- **Home**: task box ("What would you like me to do?"), voice orb ("Tap to speak or say Hey Forge"), quick actions, recent activity with outcome badges (Success / Updated / Recovered), the **Agent Status** panel (Planning task → Selecting skills → Executing actions → Verifying results), memory stats, system health, local-model selector, and cloud-learning toggle.
- **Tasks**: active and historical runs, plan, current step, approvals, cancellation, verification evidence.
- **Skills**: installed skills, versions, capabilities, tests, updates, rollback.
- **Memory**: search, edit, delete, retention.
- **Learning**: local and cloud learning status, contribution queue, skill updates.
- **System**: model health, CPU/RAM, integrations, logs, platform capability status.
- **Settings**: wake phrase, microphone, STT/TTS, model providers, tool policies, privacy, shortcuts, updates.
- The UI is a view of the service, never a second source of task or policy state. It applies the visual tokens in [techstack](./techstack.md), with keyboard navigation, screen-reader labels, contrast, and reduced motion.

**Exit criteria**

- A user can submit, approve or decline, follow, and cancel a task and see an accurate outcome, while the CLI keeps working.
- Every displayed metric has an identified, measured data source. The mockups' numbers ("842 facts", "96% success") are illustrative only and never shown as real data.

## Phase 10 — Optional cloud learning and signed skills

**Build** (TDD §10–11)

- A contribution setting that is off by default, with local filtering, preview, a pending queue, and clear and stop controls.
- Only schema-validated, minimized experience records are uploaded. Raw prompts, screenshots, audio, documents, and credentials are never sent.
- Cloud pipeline: authenticated ingestion → validation and deduplication → aggregation → candidate skill proposal → isolated evaluation → signing → canary → progressive rollout → stable.
- Client side: signature, hash, and compatibility checks, a known-good version kept locally, atomic switch, local health check, revocation, an emergency disable, and rollback that works offline.

**Exit criteria**

- Local execution works with contribution disabled or the network unavailable.
- Tampered or incompatible updates are rejected. A failed update rolls back without the cloud.
- Releases can be halted and revoked.

---

## Architecture decisions

The 11 open questions from TDD §18 and the skill-driven goal have recommended decisions recorded in [architecture/decisions.md](./architecture/decisions.md):

| # | Area | Adopted recommendation | Status |
| --- | --- | --- | --- |
| 1 | Wake-word engine | **openWakeWord** (Apache-2.0, custom `"Hey Forge"` ONNX) primary target; rolling local STT (`pw-record`/`arecord` + `lfm3-audio-2b`) interim fallback + push-to-talk | Adopted (fallback implemented; ONNX prototype next) |
| 2 | Local STT / TTS | **`lfm3-audio-2b`** via local gateway primary; **`whisper.cpp`** (STT) and **`piper` / `espeak-ng`** (TTS) offline fallbacks | Adopted & wired |
| 3 | Linux DEs | **Tier 1:** GNOME on Wayland (Ubuntu 24.04 reference) & GNOME/KDE on X11; **Tier 2:** KDE on Wayland (capability-probed); others fail closed | Adopted & probed |
| 4 | Automation & capture APIs | Linux: AT-SPI2 + XDG Portal (`Screenshot`/`RemoteDesktop`) + X11 fallbacks; Windows: UIA + `Windows.Graphics.Capture`; macOS: `AXUIElement` + `ScreenCaptureKit` | Adopted (Linux implemented; Win/macOS Phase 7) |
| 5 | Vision model & cloud VLM | **Qwen2.5-VL-3B-Instruct** (`llama.cpp`) local default; `ui.screenshot` `disabled` by default; cloud VLM only with explicit `allow_screenshots` + allow-list + per-task consent | Adopted & policy-gated |
| 6 | Cloud-model egress | `local_only` default; remote endpoints require `https://`, optional host allow-list, typed egress classes, mandatory pre-egress secret/query redaction, and visible indicator | Adopted & enforced |
| 7 | Skill format v2 | `SKILL.md` (`format_version: 2`, ≤ 64 KiB, 4 required sections), `recipes/` (v1 JSON via `recipe.run`), `references/`, `tests/`, no symlinks | Adopted & enforced |
| 8 | Risk classification | 3-tier runtime-enforced `low` / `medium` / `high` + skill risk floor (`skill.risk_level >= max(capability risks)`) | Adopted & enforced |
| 9 | Verification evidence | Independent read-only checks per task class (`url_*`, `document_text_contains`, `file_exists`, `active_window_ready`); no check ⇒ `partial`/`inconclusive`, never `verified` | Adopted & enforced |
| 10 | Contribution & release governance | Minimized `ExperienceRecord` v1 only (off by default); release gates: `low` = eval + signed CI, `medium` = +1 maintainer review, `high` = +2 security approvals + user opt-in | Adopted & enforced |
| 11 | Resource limits | Wake `< 5%` CPU / `< 150 MiB` RSS (or `≤ 4s` rolling chunk); serialized local LLM (`384` max tokens, compact at `2200` / `8192` ctx); `LoopBudget` (`12` steps / `120s` / `32k` tokens), max `4` concurrent tasks, max `100` retained tasks | Adopted & enforced |

## Product measures

| Measure | What it evaluates |
| --- | --- |
| Verified completion rate | Whether tasks achieve their stated outcome |
| Completion on unseen tasks | Whether skills generalize beyond tasks they were written for |
| False-success rate | Whether ForgeOS reports success without sufficient evidence |
| Recovery success and cancellation latency | Whether the agent handles errors and stop requests correctly |
| Steps / time per task | Efficiency of the agent loop |
| User intervention rate | Whether behavior is understandable and appropriately cautious |
| Permission-policy violations | Whether actions exceed the user's grant |
| Privacy-policy violations | Whether data is captured, retained, or shared outside policy |
| Wake-word false activations, wake-to-listening and time-to-first-response latency | Voice quality and privacy |
| Skill regression and rollback rate | Release quality and deployment health |
| Idle resource use | CPU, memory, and battery efficiency |

Establish baselines on a representative, consented task set before setting numeric targets. Report results by task, platform, application, and verification method where sample sizes allow.

See the [mission](./mission.md) for product principles, [techstack](./techstack.md) for the implementation stack, and the [technical design document](./ForgeOS_Technical_Design_Document.md) for subsystem detail.
