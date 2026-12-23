# ForgeOS — Cross-Machine Learning Architecture

Architecture proposal · Version 1.0 · December 2026

ForgeOS should use a **local-first, cloud-optional learning architecture with staged skill releases**. Every installation can learn from its own experience without an internet connection. Users who explicitly enable cloud learning can contribute approved, privacy-filtered execution evidence to a shared improvement pipeline. Improvements are tested before being distributed to other installations.

The central design principle is: **share validated knowledge, not private user history; distribute tested capabilities, not untrusted execution traces.**

| Component | Responsibility |
| --- | --- |
| **Local agent** | Rust runtime, skills, private memory, and execution verification |
| **Privacy boundary** | Consent, sanitization, data minimization, and local queue |
| **Learning service** | Aggregate evidence, analyze failures, and propose skill changes |
| **Skill distribution** | Signed versions, staged rollout, health monitoring, and rollback |

Cloud learning is optional. Local execution and private memory continue to work when cloud services are disabled or unavailable.

## 1. Architecture and trust boundaries

```mermaid
flowchart TD
    task[User task] --> runtime[Agent runtime]
    runtime --> execute[Skill execution]
    execute --> verify[Local verification]
    verify --> memory[Local episodic memory]
    memory --> lesson[Lesson candidate]
    lesson --> consent{Cloud contribution enabled?}
    consent -- No --> local[Keep locally]
    consent -- Yes --> sanitize[Consent and sanitization]
    sanitize --> queue[Encrypted upload queue]

    subgraph Cloud_Learning[Optional cloud learning]
        api[Authenticated ingestion API]
        validate[Schema and abuse validation]
        aggregate[Aggregate experience evidence]
        proposal[Generate skill improvement proposal]
        evaluate[Isolated evaluation]
        gates{All release gates pass?}
        revise[Reject or revise]
        release[Signed candidate release]
        canary[Canary deployment]
        health{Healthy and compatible?}
        halt[Halt and roll back]
        rollout[Expand staged rollout]

        api --> validate --> aggregate --> proposal --> evaluate --> gates
        gates -- No --> revise
        gates -- Yes --> release --> canary --> health
        health -- No --> halt
        health -- Yes --> rollout
    end

    queue --> api
    rollout --> update[Agent update check]
    update --> signature[Verify signature and policy]
    signature --> install[Install compatible skill]
    install --> runtime
```

There are six distinct responsibilities:

1. **Execution:** the agent performs work using skills and permitted tools.
2. **Verification:** the runtime determines whether the intended outcome occurred.
3. **Learning:** useful lessons are extracted from execution evidence.
4. **Contribution:** a separate privacy-controlled subsystem decides what, if anything, may leave the machine.
5. **Release engineering:** the cloud proposes, evaluates, signs, and gradually distributes improvements.
6. **Runtime enforcement:** each agent independently validates and executes an update under its local safety policy.

The cloud must never have unrestricted control of a user's desktop merely because the user enabled learning.

## 2. Privacy model: local-only by default

Use three distinct data domains.

| Data domain | Default location | Cloud behavior |
| --- | --- | --- |
| Private memory: preferences, personal history, paths, secrets | Local machine | Never uploaded automatically |
| Execution evidence: outcomes, timings, error categories | Local machine | Contribution requires explicit opt-in and applicable filtering |
| Shared capabilities: approved skill packages, tests, compatibility metadata | Shared registry | Downloadable after release and local verification |

### Contribution workflow

A cloud-learning setting should be an explicit, understandable choice, not a buried telemetry toggle.

1. **Enable contribution.** The user opts in to sharing eligible, sanitized execution evidence. Merely using ForgeOS, installing a skill, or downloading an update does not imply consent to upload experiences.
2. **Inspect and filter.** A local policy engine removes secrets, personal identifiers, file contents, raw screenshots, keystroke histories, and unrelated application data. Unknown or ambiguous data is excluded.
3. **Preview the contribution.** Where practical, show the user the sanitized record and its purpose before upload, especially for detailed execution lessons or new contribution categories.
4. **Upload under policy.** Send only the approved record over authenticated TLS. Support disabling contribution, clearing queued records, and requesting deletion of identifiable contribution records.

Important privacy details:

- Cloud learning must remain disabled until the user explicitly enables it.
- Turning contribution off must stop future uploads and cancel pending uploads where possible. It should not disable local memory or skill execution.
- Avoid collecting full screenshots or screen recordings as training data by default. They can contain highly sensitive information even after basic redaction.
- Use random installation identifiers or rotating pseudonyms when needed. A pseudonymous ID is not the same as anonymous data.
- Set retention periods, deletion workflows, and documented limits on deletion once aggregate statistics or published artifacts have been produced.
- Treat user-generated lessons as potentially sensitive even if they contain no obvious personal identifiers.

**Privacy boundary:** shared skill packages can be downloaded independently of experience sharing. Users should be able to benefit from improvements without contributing their own execution records.

## 3. Memory and evidence validation

ForgeOS should not interpret every successful task as a general lesson. A single run may succeed by chance, use a special environment, or appear successful without completing the user's actual goal.

### Proposed execution evidence

Each task can produce a structured record like this:

```json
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
  "consent_policy_version": "1",
  "created_at": "2026-12-21T12:00:00Z"
}
```

This is a proposed schema. Production records should use validated enums, schema versions, timestamps generated by the trusted runtime, and explicit retention rules. Even application names and environment metadata may identify a user in some contexts, so they must pass the contribution policy.

Do not include credentials, raw prompts containing private information, document contents, arbitrary command output, or full desktop action traces in this default record.

### Evidence validation pipeline

1. **Validate the event.** Check schema, size limits, timestamps, skill version, consent, and duplicate event IDs.
2. **Validate provenance.** Confirm the event came from a registered client using an approved protocol. Client signatures can establish origin, but cannot prove that the reported outcome is truthful.
3. **Validate the outcome.** Prefer observable evidence such as a created file being readable, a test passing, or a requested state change being confirmed. Distinguish direct verification from a model's self-assessment.
4. **Check for manipulation.** Detect repeated submissions, fabricated success signals, coordinated abuse, and unusual contributor patterns.
5. **Aggregate conservatively.** Track sample sizes, uncertainty, environmental differences, and conflicting outcomes. Do not treat correlated executions as independent evidence.
6. **Evaluate the proposed change.** Run reproducible tests and compare against the current skill, including failure recovery, safety, and compatibility.

### What should improve automatically?

Start with the lowest-risk forms of learning:

- Selecting a better existing skill for a task.
- Improving retrieval of relevant prior experiences.
- Tuning wait conditions, retry limits, and error recovery within approved bounds.
- Recommending new skill versions.
- Identifying application or operating-system combinations that need additional tests.

Changes to privileged actions, security policies, financial operations, destructive file operations, or permission boundaries should require stricter review and explicit authorization.

## 4. Skill versioning and distribution

A skill should be a versioned, inspectable package, not an arbitrary block of model-generated instructions.

Each package should include:

| Field | Purpose |
| --- | --- |
| `skill_id` | Stable identifier |
| `version` | Immutable semantic version |
| `content_hash` | Detects package changes |
| `manifest_version` | Defines the package format |
| `supported_platforms` | OS and application compatibility |
| `capabilities` | Declares required permissions and tools |
| `dependencies` | Identifies runtime and skill dependencies |
| `evaluation_suite` | Specifies the tests required for release |
| `release_channel` | Canary, stable, or other controlled channel |
| `signature` | Authenticates the release publisher |

For example, a candidate could progress through:

| Version | Channel | Status |
| --- | --- | --- |
| `1.2.0` | Stable | Current trusted release |
| `1.3.0-rc.1` | Candidate | Tested in isolated evaluation environments |
| — | Canary | Deploy and monitor the candidate |
| `1.3.0` | Stable release | Approved for broader distribution |

Use immutable versioned artifacts and content-addressed hashes. Never overwrite an existing release in place.

Each installation should pin the currently active skill version and retain a known-good version for rollback. Update compatibility must be checked locally, since different machines can have different permissions, applications, dependencies, and desktop environments.

## 5. Security architecture

ForgeOS needs defense in depth because the system processes potentially untrusted execution histories and distributes code or instructions that can operate real applications.

### Identity and authorization

Use authenticated clients, short-lived credentials where appropriate, least-privilege API scopes, rate limits, and key rotation. Never place server signing keys in desktop clients.

### Prompt-injection and data poisoning defense

Treat memory, web pages, task traces, and uploaded lessons as untrusted data. Do not let their contents override system policy. Use duplicate detection, provenance checks, anomaly detection, and adversarial evaluation.

### Secure skill execution

Use a declared capability manifest, sandboxing where feasible, and explicit approval for sensitive actions. A signed skill proves its publisher and integrity; it does not prove the skill is safe.

### Controlled releases

Sign release manifests, protect signing keys in a dedicated release service, maintain an auditable release history, and separate proposal generation from approval and publishing.

### Monitoring and incident response

Track regressions, crashes, failure rates, and security events. Support release revocation, emergency update blocking, and recovery to a previously trusted version.

One additional safeguard: never let an automatically generated skill update disable its own evaluation tests, expand its own permissions, or alter the update-verification mechanism.

## 6. Staged rollout and rollback

Staged rollout should be the default for shared skill updates.

The following percentages are initial policy proposals, not empirically validated thresholds.

### Stage 0 — Isolated evaluation (0%)

Run deterministic tests, simulated tasks, security checks, and platform-specific tests. The existing stable skill remains active.

### Stage 1 — Limited deployment: canary (1%)

Distribute to a small opt-in cohort or test fleet. Monitor verified task success, crashes, latency, and permission-related incidents.

### Stage 2 — Broader canary: expansion (10%)

Expand only after minimum sample sizes and observation windows are met, with no critical safety regressions.

### Stage 3 — Progressive rollout (50%)

Expand to more eligible installations, including relevant operating systems and application environments.

### Stage 4 — General availability: stable (100%)

Mark the release stable after passing the release policy. Users can still pin or defer updates according to their settings.

Percentages alone are not enough. With very few installations, one machine could represent a large percentage of the cohort without providing meaningful evidence. Use minimum observation counts, uncertainty bounds, platform-specific checks, and manual review for high-risk changes.

### Rollback triggers

Immediately halt a rollout when there is a credible critical security or safety regression. Other triggers should include:

- Verified success rate falling below the release's defined guardrail.
- Increased crash rate or application lockups.
- New permission requests not declared in the manifest.
- A reproducible destructive or unauthorized action.
- Signature or artifact-integrity verification failure.

Rollback should restore the last known-good version, stop further distribution, and preserve the evidence needed to diagnose the issue.

For particularly sensitive skills, a local emergency kill switch should disable execution even if the cloud service is unavailable.

## 7. Implementation roadmap

Build the system in phases so that cloud learning is not a dependency for a useful local agent.

### Phase 1 — Foundation: local agent and memory (first milestone)

- Rust CLI and agent execution loop.
- Typed skill manifests and capability checks.
- SQLite for local episodic memory and task events.
- Structured task outcomes and verification records.
- Local inspection and deletion commands.
- No cloud uploads.

**Exit criterion:** tasks can execute, verify results, and store inspectable evidence reliably.

### Phase 2 — Local learning

- Extract candidate lessons from verified task outcomes.
- Track evidence, confidence, and contradictory results.
- Test candidate strategies against a local evaluation suite.
- Keep proposed changes separate from active skills.

**Exit criterion:** ForgeOS can demonstrate that a learned strategy improves task outcomes without compromising safety.

### Phase 3 — Optional cloud contribution

- Build the authenticated ingestion API.
- Add explicit consent, local sanitization, and upload previews.
- Implement schema validation, rate limits, deduplication, and retention.
- Add a revocable contribution setting and queue controls.

**Exit criterion:** test contributions can be uploaded, audited, and deleted according to documented policy.

### Phase 4 — Cloud evaluation and skill registry

- Aggregate evidence across installations.
- Generate candidate skill changes.
- Run isolated, reproducible evaluations.
- Publish immutable, signed artifacts.
- Maintain release channels and a known-good version.

**Exit criterion:** an improvement can move from evidence to a verified release with a full audit trail.

### Phase 5 — Staged rollout and fleet health

- Canary deployments and progressive rollout.
- Local signature verification and compatibility checks.
- Regression monitoring and automatic rollout halt.
- Rollback, revocation, and emergency disable controls.
- Support Linux, Windows, and macOS differences.

**Exit criterion:** a bad release can be halted and recovered from without relying on the cloud being healthy.

### Phase 6 — Scale the learning system

- Add semantic retrieval where it measurably helps.
- Improve cross-platform evaluations.
- Introduce stronger poisoning defenses and abuse detection.
- Consider model fine-tuning only if justified by the quality, volume, and permitted use of the data.

**Exit criterion:** demonstrate measurable gains across representative tasks and environments.

## 8. Suggested initial technology choices

| Area | Initial choice |
| --- | --- |
| Desktop agent | Rust |
| Local memory | SQLite |
| Local inference | llama.cpp |
| Cloud API | Rust + Axum |
| Cloud relational data | PostgreSQL |
| Background processing | A simple worker process initially |
| Skill packages | Immutable, signed artifacts |
| Evaluation environment | Isolated containers or virtual machines |
| Monitoring | Structured logs and metrics |
| Deployment | Versioned service and worker releases |

Do not start with a complex event-streaming platform, a large vector database, or distributed model training. First prove that ForgeOS can produce trustworthy execution evidence and that the evidence leads to better skills.

## 9. Success metrics

Measure learning quality, not just the number of memories collected.

| Metric | What it tells us |
| --- | --- |
| Verified task success rate | Whether skills actually complete tasks |
| Recovery success rate | Whether failure handling works |
| Regression rate | Whether new versions break existing workflows |
| Cross-platform success | Whether improvements generalize |
| Time to successful completion | Whether tasks become more efficient |
| False-success rate | Whether the verification system incorrectly declares success |
| Privacy-policy violations | Whether prohibited data leaves the device |
| Rollback rate | Whether releases are being deployed too aggressively |

Establish a baseline before setting targets. Success rates should be measured on comparable task sets and environments, with confidence intervals where sample sizes permit.

## Final architectural decision

ForgeOS should have two independent distribution paths:

- **Experience contribution:** optional, user-controlled, privacy-filtered, and disabled by default.
- **Capability distribution:** available to users who want improved skills, even if they never share their own experiences.

This means the product can improve collectively without requiring users to give up local control.

The first implementation milestone should be the local Rust execution and verification pipeline, because everything else depends on the quality of the evidence it produces. Once that is trustworthy, cloud learning becomes a controlled extension of ForgeOS rather than a risky dependency.

## Current CLI prototype

The Rust CLI checks the configured model server, lists planned capabilities, requests a structured task plan, launches allow-listed applications after confirmation, supports consent-gated observation and teaching traces, and can open a user-supplied URL in Firefox after confirmation. Direct skill manifests support a small set of bounded operations, including narrowly scoped accessible-button activation and text entry. Model-generated plans and teaching traces still do not execute; general UI automation remains unavailable.

Copy `.env.example` to `.env` for local model configuration. Keep `.env` private; it is ignored by Git. Then run:

```sh
cargo run -- check-model
cargo run -- policy status
cargo run -- policy set ui.activate ask
cargo run -- policy set ui.type_text ask
cargo run -- validate-skill ./my-skill.json
cargo run -- install-skill ./my-skill.json
cargo run -- activate-skill browser.open-url 1.0.0
cargo run -- rollback-skill browser.open-url
cargo run -- list-installed-skills
cargo run -- run-skill ./my-skill.json "https://example.com"
cargo run -- run-installed-skill browser.open-url 1.0.0 "https://example.com"
cargo run -- run-task "Open Firefox" "https://example.com"
cargo run -- history status
cargo run -- history enable
cargo run -- history list
cargo run -- launch firefox
cargo run -- launch writer
cargo run -- navigate "https://example.com"
cargo run -- observe firefox
cargo run -- observe writer
cargo run -- teach firefox
cargo run -- teach writer
cargo run -- plan "Open Firefox and navigate to the page I specify"
```

Observation asks for separate consent, then reads a bounded list of accessible names and roles from the selected application's active window. UI labels can contain private information; ForgeOS does not store or send the result. The `observe` command is read-only and does not click, type, or capture screenshots.

Teaching also requires explicit consent. It records only target-app focus, state, selection, and accessibility-tree events in the active window. Accessible names may contain private or typed text; each name is redacted by default during review. Use `pause`, `resume`, `stop`, or `cancel` in the terminal. Only a reviewed draft explicitly approved for saving is written under `$XDG_DATA_HOME/forgeos/teaching-drafts/` (or `~/.local/share/forgeos/teaching-drafts/`). These reference traces are marked non-executable and are not yet V1 skill manifests.

`navigate` accepts only HTTP(S) URLs without embedded credentials and requires confirmation for each request. The URL is passed to Firefox as a process argument, so avoid including secrets in it. Firefox may follow redirects or initiate downloads according to its settings. After navigation, a separate consent prompt offers a bounded AT-SPI check of Firefox toolbar text-entry labels and the address-bar value; web-page content is not traversed. ForgeOS does not store or send the observed value; verification succeeds only when the normalized address-bar value exactly matches the requested URL. This verifies the address-bar destination, not page-load completion or site content. If the bar cannot be identified or differs, the result remains unverified. ForgeOS does not fill or submit forms.

`validate-skill` checks a Version 1 manifest's structure and safety constraints only; it does not install or run the skill. User-authored manifests and teaching traces remain separate, and teaching traces remain non-executable.

`run-skill` accepts supported operations including allow-listed application launch, bounded observation, exact-name button activation, reviewed text entry into a uniquely named empty accessible field, browser navigation, and bounded workspace reads or new-file writes. Browser navigation requires the `task.url` input reference and exact URL verification; other skills can omit a URL. The runner displays the validated skill ID, declared preconditions, and each action; the user must confirm the preconditions. Observation, activation, and text entry require their respective tool policies; activation and text entry are disabled by default (`cargo run -- policy set ui.activate ask` and `cargo run -- policy set ui.type_text ask` enable per-action approval). Text entry also requires observation authorization, accepts only bounded single-line text, refuses non-empty or ambiguous fields, skips Firefox page content, verifies exact readback, and cannot retry. Button activation considers only a unique visible enabled button in the selected app's active window and supports only its accessibility `click` action; it cannot retry. `window_title_matches` can verify an exact bounded active-window title for a declared Firefox or LibreOffice Writer target, subject to the `ui.observe` policy; the title is not included in the verification result. `url_origin_matches` can compare the requested and address-bar origins (scheme, host, and effective port), ignoring path, query, and fragment; it requires a declared Firefox target and `ui.observe` authorization, while navigation skills still require exact URL verification. `document_text_contains` can check whether a reviewed phrase occurs in one uniquely identified active LibreOffice Writer document-text node; the phrase is limited to 512 characters, the read to 64 Ki characters, and the result exposes no document contents. It requires `ui.observe` authorization and separate observation consent; unavailable, ambiguous, oversized, or truncated text is not treated as verified. Workspace writes are limited to new files in the workspace root and never overwrite existing files.

`install-skill` currently saves only the supported Firefox navigation workflow in the private local skill registry; the installer refuses to overwrite an existing `ID@version`, so an update requires a new version. The first installed version is active by default; newer versions remain inactive until selected. `activate-skill` switches the active version for `run-task`, and `rollback-skill` swaps back to the previously active version. `list-installed-skills` revalidates and shows active state. `run-installed-skill` selects an exact ID and version and retains the same per-run action confirmation and separate verification consent. Broader natural-language matching and installing the other directly executable operations remain future work.

`run-task` currently matches only explicit Firefox/browser navigation wording, requires the URL as a separate argument, and uses the active version of the matching installed skill. If multiple active skills match, it refuses to choose. It does not use a model to select a skill. The selected action still requires per-run confirmation, with separate consent for address-bar verification.

Navigation history is disabled by default. Use `history enable` to opt in, `history list` to inspect entries, `history disable` to stop future recording, and `history clear` to delete entries after confirmation. It records direct Firefox navigation and saved-skill runs, storing only run source, optional skill ID/version, timestamp, and outcome; task text, URLs, and UI content are excluded. At most 100 entries are kept.

Optional spoken input/output and a read-only internet-search tool are not implemented by the current CLI.

See the [project structure](./docs/architecture/project-structure.md) for the module layout and planned adapter boundaries, and the [Phase 0 specifications](./docs/phase-0/README.md) for the initial platform and safety scope.
