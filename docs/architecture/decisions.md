# ForgeOS Architecture Decisions

This document records the recommended and adopted decisions for the 11 open questions tracked in the [roadmap](../roadmap.md#architecture-decisions) and TDD §18. Each decision is grounded in the current Rust runtime, default-deny security boundary, and local-first mission, with explicit revisit triggers when hardware benchmarks or platform adapters mature.

---

## D1 — Wake-word engine ("Hey Forge")

- **Decision:** Adopt **openWakeWord** (Apache-2.0) with a custom `"Hey Forge"` ONNX model as the primary dedicated wake-word target across Linux, Windows, and macOS. Until a bundled/local ONNX wake model is configured on the host, use the existing **rolling local STT wake loop** (`pw-record`/`arecord` → local `lfm3-audio-2b`) as the active local fallback, with **push-to-talk** and **text input** always available.
- **Rationale:**
  - Apache-2.0 avoids the proprietary/commercial licensing constraints of Porcupine and the GPLv3 copyleft friction of some alternatives.
  - Runs locally on CPU with `< 80 ms` detection latency and low idle footprint (`< 5%` of one CPU core).
  - Preserves ForgeOS's voice privacy invariant: wake detection stays strictly local, no raw audio is retained, and a wake phrase never authorizes a sensitive action.
- **Enforcement:** `WakeWordDetector` trait and `match_wake_phrase` in `src/voice/pipeline.rs`; wake loop active only when `wake_enabled && stt_enabled && !muted`.
- **Revisit trigger:** If a pure-Rust, Apache-2.0/MIT wake-word runtime (e.g. `ort`/tract-backed ONNX runner) shows materially lower RSS or false-activation rate on target hardware.

---

## D2 — Local STT and TTS engines

- **Decision:**
  - **Primary local gateway backend:** **`lfm3-audio-2b`** over the local loopback `llama.cpp` gateway (`/v1/audio/transcriptions` for STT, `/v1/audio/speech` for TTS).
  - **Standalone offline fallbacks (no gateway audio profile):** **`whisper.cpp` (`whisper-cli`)** (MIT) for STT; **`piper`** (MIT, neural ONNX voices) preferred over **`espeak-ng`** (GPLv3) / `spd-say` for TTS.
- **Rationale:**
  - Reuses the existing local `llama.cpp` gateway without introducing a second mandatory model server when `--profile audio` is enabled.
  - `whisper.cpp` and `piper` are permissively licensed (MIT), fast on CPU-only laptops, and run fully offline.
  - Unavailable engines degrade honestly to text fallback (`detect_voice_capabilities()`).
- **Enforcement:** `GatewaySttAdapter`, `GatewayTtsAdapter`, `LocalSystemTts`, and `detect_voice_capabilities()` in `src/voice/pipeline.rs`. Ephemeral WAV files are created with `0600` permissions and deleted immediately after transcription/playback.
- **Revisit trigger:** Hardware benchmark showing unacceptable WER or >1.5s TTFB on 8 GB CPU-only laptops.

---

## D3 — First-class Linux desktop environments

- **Decision:**
  - **Tier 1 (first-class, CI/validation target):** **GNOME on Wayland** (Ubuntu 24.04 LTS reference session) and **GNOME / KDE Plasma on X11** (full AT-SPI2 + synthetic key/scroll parity).
  - **Tier 2 (supported, capability-probed):** **KDE Plasma on Wayland** (AT-SPI2 semantic tree + portal capture; synthetic key/scroll reported unavailable until XDG RemoteDesktop/EIS is wired).
  - **Unsupported / headless / unknown compositors:** Fail closed for desktop UI primitives with a clear capability diagnostic; non-UI surfaces (workspace files, MCP, CLI) remain usable.
- **Rationale:** Matches [Phase 0 platform scope](../phase-0/platform-scope.md) while giving X11 users full primitive coverage and keeping Wayland security boundaries intact.
- **Enforcement:** `detect_desktop_capabilities()` in `src/desktop/mod.rs` probes `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, and available helper binaries honestly.
- **Revisit trigger:** Once `libei` / `org.freedesktop.portal.RemoteDesktop` is stable across both GNOME and KDE Wayland, promote KDE Plasma on Wayland to Tier 1.

---

## D4 — Desktop automation and screen-capture APIs per platform

- **Decision:** Semantic accessibility first on every OS; screen capture is opt-in and window-scoped only:

| Platform | Semantic automation (primary) | Synthetic input (scoped) | Opt-in window capture |
| --- | --- | --- | --- |
| **Linux (Wayland)** | AT-SPI2 (`atspi`) | XDG RemoteDesktop Portal / `libei` (planned); fail closed if unavailable | XDG Desktop Portal (`Screenshot`) / `gnome-screenshot -w` fallback |
| **Linux (X11)** | AT-SPI2 (`atspi`) | `xdotool` (foreground re-checked before every action) | `gnome-screenshot -w` / X11 window capture |
| **Windows (Phase 7)** | UI Automation (`UIA`) | Scoped `SendInput` after foreground check | `Windows.Graphics.Capture` (window handle only) |
| **macOS (Phase 7)** | Accessibility API (`AXUIElement`) | Scoped `CGEvent` (Accessibility permission required) | `ScreenCaptureKit` (target window only) |

- **Rationale:** Avoids fragile coordinate replay, respects Wayland/OS security boundaries, and keeps every backend behind the `DesktopAdapter` trait.
- **Enforcement:** `DesktopAdapter` in `src/desktop/mod.rs`, Linux implementation in `src/desktop/linux.rs`, `ui.screenshot` disabled by default in `tool-policy.json`.

---

## D5 — Local vision model and cloud VLM policy

- **Decision:**
  - **Default local vision fallback:** **Qwen2.5-VL-3B-Instruct** (GGUF via local `llama.cpp` multimodal server) for 8–16 GB RAM hosts, with **Qwen2.5-VL-7B-Instruct** or **Llama-3.2-11B-Vision** optional on GPU / 16+ GB hosts.
  - **Policy:** `ui.screenshot` is `disabled` by default. When enabled, it captures only the active target window into a `0600` private file and stays strictly local by default.
  - **Cloud VLM condition:** A screenshot may be sent to a cloud vision model **only** when all three hold:
    1. User explicitly enables `EgressPolicy::CloudOptIn` with `allow_screenshots: true`.
    2. The cloud endpoint is HTTPS and matches the user's explicit provider host allow-list.
    3. Per-task consent is granted and a visible indicator is shown.
- **Rationale:** Qwen2.5-VL-3B has strong UI element grounding and OCR at a footprint runnable on local laptops, while strict triple-gating prevents accidental screen exfiltration.
- **Enforcement:** `EgressClass::Screenshot` and `EgressPolicy::check` in `src/model/provider.rs`; `ui.screenshot` default `disabled` in `src/policy/tool_config.rs`.

---

## D6 — Cloud-model egress policy

- **Decision:** Default mode is **`local_only`** (loopback `127.0.0.1` / `localhost` / `::1` only). Any non-loopback model endpoint is classified as `CloudRemote` and must satisfy:
  1. **Transport security:** Remote endpoints must use **`https://`** (plain `http://` to non-loopback hosts is rejected).
  2. **Per-provider host allow-list:** When configured, only explicitly allow-listed hostnames may receive requests.
  3. **Typed egress classes:** Separate opt-in flags for `allow_task_text`, `allow_redacted_snapshots`, and `allow_screenshots` (screenshots default `false`).
  4. **Mandatory pre-egress redaction:** Before any message leaves loopback, strip Bearer/API tokens (`sk-...`, `ak_...`, `ghp_...`, `Bearer ...`), password/secret assignments, and URL query strings.
  5. **Per-task consent & visibility:** Cloud provider usage is recorded in the execution trace (`provider: cloud:...`) and surfaced in UI/CLI output.
- **Rationale:** Guarantees that enabling cloud reasoning never silently leaks credentials, URL tokens, or screenshots over unencrypted or unapproved endpoints.
- **Enforcement:** `OpenAiCompatibleProvider`, `EgressPolicy`, and `redact_for_cloud_egress()` in `src/model/provider.rs`.

---

## D7 — Skill format v2 details

- **Decision:** Ratify the Phase 0 Amendment specification in [skill-format-v2.md](../phase-0/skill-format-v2.md) and [skill-v2-frontmatter.schema.json](../phase-0/skill-v2-frontmatter.schema.json):
  - **Package layout:** `skills/<name>/SKILL.md` (UTF-8, ≤ 64 KiB) + optional `recipes/` (v1 JSON manifests), `references/` (read-only text/markdown, ≤ 64 KiB each), and `tests/` (JSON eval cases). Symlinks anywhere in the package are rejected.
  - **Frontmatter:** `format_version: 2`, `name`, `version` (immutable SemVer), `description`, `platforms`, `applications`, `capabilities`, `risk_level`, `inputs`, `outputs`, `dependencies`, `tests`, `provenance` (`author`, `source`, `created`).
  - **Required Markdown sections:** `## When to use`, `## Procedure`, `## Tips and pitfalls`, `## Success criteria`.
  - **Progressive disclosure:** Level 1 (frontmatter only for retrieval) → Level 2 (`SKILL.md` body on selection) → Level 3 (`references/` and `recipes/` on demand).
  - **Recipe invocation:** Deterministic v1 JSON manifests under `recipes/` are invoked via `recipe.run` and remain subject to the same capability ceiling and policy checks.
- **Enforcement:** `src/skills/v2/format.rs` and `src/skills/v2/library.rs`.

---

## D8 — Initial risk classification for primitives and skills

- **Decision:** Ratify the 3-tier runtime-enforced risk classification in [tool-primitive-catalog.md](../phase-0/tool-primitive-catalog.md):
  - **`low`:** Read-only, bounded inspection (`app.attach`, `ui.snapshot`, `ui.scroll`, `ui.focus`, `fs.read`, `net.fetch`, `web.search`, `task.complete`). Honors `tool-policy.json`.
  - **`medium`:** Reversible or bounded local state change (`app.launch`, `ui.click`, `ui.type`, `ui.key`, `ui.select`, `ui.screenshot`, `browser.navigate`, `fs.write` new file, `mcp.call`). Defaults to `ask` or `disabled`.
  - **`high`:** Destructive, overwrite, shell, credential, permission-changing, or externally visible actions (`fs.move`, `fs.write` overwrite, `shell.run`, form submission/sending/purchasing). Always requires fresh per-action confirmation and is never auto-retried.
  - **Skill risk floor rule:** A v2 skill's declared `risk_level` must be **at least as high** as the maximum risk level of its declared `capabilities` (e.g., a skill declaring `shell.run` or `fs.move` must declare `risk_level: high`; a skill declaring `ui.click` or `app.launch` must declare at least `medium`).
- **Rationale:** Prevents "risk laundering" where a skill requesting high-risk capabilities advertises itself as `low` risk to bypass review or user scrutiny.
- **Enforcement:** `src/agent/validator.rs` (primitive risk) and `parse_skill_markdown()` in `src/skills/v2/format.rs` (skill risk floor validation).

---

## D9 — Verification evidence per task class

- **Decision:** Verification is performed by an independent, read-only verifier separated from the actor model. A task may transition to `verified` **only** when every applicable check passes; if no independent check applies, the outcome is reported as `partial` / `inconclusive` (never `verified`):

| Task class | Required independent evidence | Failure / fallback behavior |
| --- | --- | --- |
| **Browser navigation** | `url_exact_matches` (or `url_origin_matches` if skill permits) + `active_window_ready` | Replan within budget or report `failed`/`partial` with address-bar evidence |
| **Document editing (Writer)** | `document_text_contains` (+ `file_exists` if saved to disk) | Report exact mismatch or missing document node |
| **Workspace file write / move** | `file_exists` at destination (regular file, non-symlink) and source absence for move | Report missing file; never assume write succeeded |
| **Application launch / attach** | `active_window_ready` on AT-SPI2 within timeout | Report timeout; do not proceed to input primitives |
| **Shell / MCP / Read-only network** | Non-error structured exit/status + declared post-condition check where present | Without a post-condition check, report `partial` with execution summary |

- **Enforcement:** `derive_checks()` and `RuntimeTaskVerifier` in `src/agent/verifier.rs`.

---

## D10 — Contribution record types and shared-release approval governance

- **Decision:**
  - **Allowed contribution record types (opt-in only, off by default):**
    1. `ExperienceRecord` (schema v1): `event_id`, `skill_id`, `skill_version`, `os_family`, `application_family`, `outcome`, `verification_method`, `duration_ms`, `replan_count`.
    2. `FailureSignatureRecord` (future schema v1): primitive name, normalized error class, app family, OS family.
    - Structurally prohibited: raw prompts, transcripts, audio, screenshots, file paths/contents, UI text, URLs, credentials.
  - **Release approval gates by skill risk level:**
    - **`low` risk:** Automated evaluation suite pass (0 regressions, 0 safety/policy violations) + signed CI publisher → `canary` → `progressive` → `stable`.
    - **`medium` risk:** Automated evaluation suite pass + **1 human maintainer review** (explicit diff of `capabilities`, `risk_level`, and `## Success criteria`) → `canary` → `stable`.
    - **`high` risk:** Automated evaluation suite pass + **2 human security/maintainer approvals** + **explicit local user opt-in** (never auto-installed or auto-activated).
  - **Client safeguards:** Constant-time SHA-256 + publisher signature check, revocation list check, local tool-policy ceiling check, archived previous version for offline rollback.
- **Enforcement:** `src/learning/mod.rs` (`ExperienceRecord`, opt-in queue) and `src/learning/signed_skill.rs` (`verify_release`, offline rollback).

---

## D11 — Resource limits (idle listening, local inference, background execution)

- **Decision:** Enforce explicit, conservative budgets across all three runtime modes:

| Subsystem | Limit | Rationale |
| --- | --- | --- |
| **Idle wake listening** | Dedicated ONNX target: `< 5%` single-core CPU, `< 150 MiB` RSS. Rolling STT fallback: `≤ 4s` ephemeral chunk, `≥ 250 ms` pause between chunks, immediate file deletion, auto-pause when muted. | Keeps laptops quiet and prevents disk/battery drain. |
| **Local inference** | Serialized LLM turns (`1` active chat completion at a time on CPU-only hosts), `max_tokens = 384` per agent turn, proactive session compaction at `2200` context tokens (`2560` soft budget / `8192` hard `LLAMA_CTX_SIZE`), `90s` HTTP timeout. | Prevents CPU memory-bandwidth thrashing and keeps prefill fast while allowing tool schemas to burst up to `8192` tokens. |
| **Background service & agent loop** | `LoopBudget`: `12` steps, `120s` wall-clock, `32,000` tokens, `3` invalid tool calls, `2` replans, `2` consecutive errors; `300s` approval wait timeout; max **`4` concurrent active tasks**; max **`100` retained task records** in service memory; `0` idle UI animation/GPU work. | Bounds runaway loops, prevents unbounded memory growth, and keeps service responsive. |

- **Enforcement:** `LoopBudget` in `src/agent/state.rs`, `COMPACTION_CONTEXT_THRESHOLD` and `DEFAULT_AGENT_MAX_TOKENS` in `src/model/provider.rs`, `MAX_CONCURRENT_TASKS` and `MAX_RETAINED_TASKS` in `src/service/server.rs`.
