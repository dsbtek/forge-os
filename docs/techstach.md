# ForgeOS Technical Stack

This is a proposed stack for a local-first desktop agent that learns workflows through explicit teaching, launches applications, executes approved tasks, and verifies outcomes. It builds on the Rust and local `llama.cpp` direction in the README and the OpenAI-compatible model gateway described in the [model integration guide](./model-integration.md).

Choices below distinguish the recommended first implementation from future options. They are architecture recommendations, not claims that every component is already implemented.

## Architecture at a glance

```mermaid
flowchart LR
    User[User] --> UI[CLI or desktop UI]
    UI --> Agent[Rust agent runtime]
    Agent --> Policy[Permission and risk policy]
    Agent --> Models[Local model gateway]
    Models --> Llama[llama.cpp models]
    Agent --> Skills[Versioned local skills]
    Agent --> Desktop[Application adapters]
    Desktop --> Apps[Approved desktop applications]
    Agent --> Verify[Task verification]
    Verify --> Store[Local SQLite store]
    Agent -. explicit opt-in only .-> Cloud[Optional learning and skill registry]
```

The model proposes and interprets; deterministic policy and application adapters enforce what can actually happen. The model must not receive unrestricted operating-system access.

## Recommended components

| Area | First implementation | Role |
| --- | --- | --- |
| Agent runtime | Rust | Task lifecycle, policy enforcement, skill execution, and adapter coordination |
| User interface | CLI first; desktop UI when execution flows stabilize | Task entry, teaching controls, approvals, progress, and skill inspection |
| Model serving | Local `llama.cpp` behind its OpenAI-compatible API | Local inference with replaceable model choices |
| Model orchestration | Rust client for the compatible chat and embeddings endpoints | Routing, structured extraction, planning, and memory retrieval |
| Initial models | Use the model IDs documented in the model integration guide, selected by task and hardware | Lightweight local inference; benchmark before changing model defaults |
| Skill format | Versioned JSON or TOML manifest plus structured steps | Declare prerequisites, adapter requirements, capabilities, recovery, and verification |
| Desktop automation | Rust adapter interface; implement one OS backend first | Launch applications, inspect UI state, and issue permitted actions |
| Preferred UI access | Application APIs and OS accessibility/UI automation interfaces where available | More robust and inspectable than screen-coordinate-only control |
| Local persistence | SQLite | Skills, task metadata, consent settings, and user-controlled local history |
| Embeddings | Local embedding endpoint from the model service | Optional semantic retrieval of approved memories and skill descriptions |
| Cloud services | None required for the local MVP | Later, optional consented evidence ingestion and signed skill distribution |

## Runtime boundaries

Keep the runtime divided into explicit stages:

1. **Task intake:** retain the user's request and its scope.
2. **Planning:** produce a structured plan using the local model; validate its shape and required fields.
3. **Authorization:** compare requested operations with declared skill capabilities and the user's grants.
4. **Execution:** dispatch only validated operations to a supported application adapter.
5. **Observation and verification:** check the application state and task-specific success conditions.
6. **Reporting and learning:** summarize what happened; persist only data allowed by local settings and retention policy.

Model responses, application text, web content, and learned workflows are untrusted inputs. They cannot modify the permission policy, grant new capabilities, or redefine what counts as verified success.

## Desktop automation approach

- Prefer semantic controls: application APIs, accessibility trees, and supported UI automation frameworks.
- Use screenshots or image-based interaction only when semantic controls are unavailable and the user has explicitly enabled that mode.
- Do not record screen contents, keystrokes, or clipboard data outside a clearly indicated teaching session.
- Keep app launch targets and command arguments constrained by configuration; do not execute arbitrary model-generated shell commands.
- Re-check foreground application and relevant UI state before sensitive steps.
- Add timeouts, cancellation, action bounds, and a fail-closed behavior for unexpected state.
- Require confirmation for destructive, financial, account, permission, or externally visible actions.

Start with one operating system and a narrow application set. Select the automation backend after validating its accessibility coverage and maintenance status on that target platform; keep it behind an adapter interface so it can be replaced.

## Skill package shape

A skill should describe a workflow rather than store an opaque, unbounded action recording. Its manifest should include:

- Stable skill identifier and immutable version.
- Human-readable purpose and supported application/platform versions.
- Preconditions and expected starting state.
- Required capabilities and permission level.
- Structured action steps that refer to approved adapter operations.
- Bounded retry and recovery behavior.
- Verification conditions and known limitations.
- Provenance, creation/update metadata, and evaluation references.

Changes to permissions or verification requirements should be reviewed as meaningful behavior changes, not silently inherited from the previous version.

## Memory and data handling

- Use SQLite for the local MVP; avoid adding a vector database until retrieval needs are measured.
- Keep workflow definitions, private memories, temporary reasoning, and execution evidence as separate data classes.
- Apply per-user/application/session scoping where applicable, consistent with the model integration guide.
- Keep internal model calls stateless where possible; only persist clean user-facing turns when the user has enabled that behavior.
- Provide inspect, export, delete, retention, and clear-pending-contribution controls.
- Keep cloud contribution off by default. If introduced, upload only minimized, policy-approved evidence after explicit opt-in; do not upload raw demonstrations by default.

## Security and reliability baseline

- Enforce capabilities in Rust code independently of model output.
- Use structured schemas and strict validation for model plans, skill packages, and adapter calls.
- Treat application content and learned skills as potentially adversarial.
- Keep secrets out of prompts, logs, skills, and local task evidence.
- Verify signatures and hashes before installing remotely distributed skills.
- Maintain a known-good skill version and support local disable and rollback.
- Record enough sanitized diagnostic metadata to debug failures without retaining sensitive screen or document contents.

## Delivery order

1. Rust task lifecycle, model gateway, structured plans, and policy boundary.
2. One-platform application launching and bounded, consent-gated state observation.
3. Explicit teaching traces, user review, private local persistence, then authoring executable skills.
4. Controlled replay, task-specific verification, cancellation, and recovery.
5. Additional adapters and optional memory retrieval based on measured needs.
6. Cloud learning and signed skill distribution only after local execution is reliable.

See the [roadmap](./roadmap.md) for phase exit criteria and the [mission](./mission.md) for product principles.
