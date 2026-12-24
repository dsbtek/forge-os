# ForgeOS — Usage & Testing Guide

This guide explains how to build, test, configure, and run ForgeOS across its CLI, agent loop, background service, and Control Center UI.

---

## 1. Prerequisites

- **Rust** (stable toolchain with `cargo`).
- **Linux desktop** (Ubuntu 24.04 LTS / GNOME recommended) for AT-SPI2 desktop automation (`firefox`, `libreoffice-writer`).
- **Local model server (optional for unit tests, required for live `agent` / `plan` runs):** an OpenAI-compatible `llama.cpp` server. Configure via `.env` or CLI flags:
  ```bash
  export LLAMA_BASE_URL="http://127.0.0.1:8080"
  export LLAMA_MODEL="general-assistant"
  # Optional if your gateway requires a bearer token:
  # export API_KEY="..."
  ```
- **Optional Linux helpers:**
  - `xdotool` (X11 only) for `ui.key` and `ui.scroll` (Wayland restricts synthetic input injection).
  - `gnome-screenshot` for opt-in `ui.screenshot` target-window capture.
  - `espeak-ng` or `spd-say` for local `voice speak`.

---

## 2. Testing ForgeOS

### Full Rust unit & integration test suite
Runs all 122 tests (unit tests, safety & reliability integration tests, live Unix domain socket IPC tests, SHA-256 & signed-release tests, memory & policy tests) with zero external services required:

```bash
cargo test
```

### Repeatable safety & reliability evaluation suite
Runs the 6 built-in evaluation cases (verified completion, replanning recovery, UI divergence stop-and-ask, permission denial, prompt-injection rejection, and false-success prevention):

```bash
cargo run -- eval
```

Expected: `"failed": 0`, `"false_success_count": 0`, `"policy_violation_count": 0`.

### Validate bundled Skill v2 packages & recipes
```bash
cargo run -- skills-v2 validate skills/desktop-app-basics
cargo run -- skills-v2 validate skills/firefox-basics
cargo run -- skills-v2 validate skills/writer-basics
```

### Check local environment capabilities
```bash
# Check local model server health
cargo run -- check-model

# Check allow-listed desktop apps and OS compatibility matrix
cargo run -- apps
cargo run -- platform

# Check local audio / STT / TTS availability
cargo run -- voice capabilities
```

---

## 3. Configuring Tool Policies

ForgeOS is **default-deny / ask-by-default**. Every tool primitive is governed by `~/.local/share/forgeos/tool-policy.json` (`0600` private permissions).

```bash
# View current approval modes (disabled, ask, auto)
cargo run -- policy status

# Enable a tool with interactive confirmation (recommended)
cargo run -- policy set ui.activate ask
cargo run -- policy set ui.type_text ask
cargo run -- policy set workspace.read ask

# Enable opt-in target-window screenshots or sandboxed shell (both disabled by default)
cargo run -- policy set ui.screenshot ask
cargo run -- policy set shell.run ask

# Reset all policies back to safe defaults
cargo run -- policy reset
```

> **Note:** High-risk primitives (`shell.run`, `fs.move`) always require fresh per-action confirmation even if set to `auto`.

---

## 4. Working with Skills (v2 `SKILL.md`)

Bundled starter skills live in [`skills/`](../skills/). User-installed skills live in `~/.local/share/forgeos/skills-v2/`.

```bash
# List discovered v2 skills and whether local tool policy allows them
cargo run -- skills-v2 list

# Inspect full metadata, policy status, and SKILL.md instructions
cargo run -- skills-v2 show firefox-basics

# Test hybrid retrieval (embeddings + BM25 fallback when offline)
cargo run -- skills-v2 retrieve "Open Firefox and navigate to https://example.com"
```

---

## 5. Running Tasks with the Agent Loop (CLI)

### Planning only (no actions executed)
```bash
cargo run -- plan "Open Firefox and go to https://example.com"
```

### Bounded, policy-gated agent loop
```bash
cargo run -- agent "Open Firefox and inspect the toolbar" \
  --max-steps 8 \
  --max-seconds 90 \
  --max-tokens 16000
```

Useful flags:
- `--save-draft <skill-name>`: if the run ends `verified`, saves a reviewable `SKILL.md` draft to `~/.local/share/forgeos/skill-drafts-v2/<skill-name>/` (never auto-activated).
- `--cloud-opt-in`: explicitly allows sending task text / redacted snapshots to a non-loopback HTTPS model endpoint (blocked by default).
- Press **Ctrl+C** at any time to cancel cleanly.

### Reviewing & promoting a drafted skill
```bash
# List local drafts
cargo run -- skills-v2 draft-list

# Promote a reviewed draft (runs `eval` gate first; archives prior version for rollback)
cargo run -- skills-v2 promote my-draft-skill
```

---

## 6. Running the Background Service & Control Center UI

The background service owns tasks independently of any CLI or browser window over a private `0600` Unix domain socket (`~/.local/share/forgeos/service.sock`) authenticated with a 256-bit per-user token (`~/.local/share/forgeos/service.token`).

### Terminal 1 — Start the background service
```bash
cargo run -- service serve
```

### Terminal 2 — Control the service from CLI
```bash
# Check health
cargo run -- service health

# Submit a background task (keeps running even if you close this terminal)
cargo run -- service submit "Open Firefox and check the active window"

# Inspect all tasks or one specific task ID
cargo run -- service status
cargo run -- service status <task_id>

# Respond to a pending approval on a background task
cargo run -- service approve <task_id> approve   # or: deny | cancel

# Cancel a running task
cargo run -- service cancel <task_id>

# Stop the background service gracefully
cargo run -- service stop
```

### Terminal 3 — Launch the Control Center UI
With `service serve` running, start the loopback-only Control Center bridge:

```bash
cargo run -- ui --port 4789
```

Open **http://127.0.0.1:4789** in your browser (or wrap `apps/forge-ui/` with Tauri using `apps/forge-ui/src-tauri/tauri.conf.json`).
- **Home**: submit tasks, toggle voice, view live Agent Status, real Memory Stats, and Recent Activity.
- **Tasks**: approve/deny/cancel active tasks and inspect verification evidence.
- **Skills / Memory / Learning / System / Settings**: inspect live v2 skills, search local memory, check off-by-default cloud learning, and view policies and platform capabilities.

---

## 7. Memory, Voice, MCP & Optional Cloud Learning

### Local Memory
```bash
cargo run -- memory add "Prefer exporting Writer drafts as PDF" --kind semantic --scope user --retention-days 90
cargo run -- memory list
cargo run -- memory search "PDF Writer"
cargo run -- memory show mem-1
cargo run -- memory stats
cargo run -- memory forget mem-1
```

### Voice Settings & Local TTS
```bash
cargo run -- voice status
cargo run -- voice set-wake-phrase "Hey Forge"
cargo run -- voice enable-wake      # independent of desktop permissions
cargo run -- voice enable-tts
cargo run -- voice speak "ForgeOS is ready."
cargo run -- voice mute             # immediately ends active capture
```

### External MCP Servers
```bash
cargo run -- mcp list
cargo run -- mcp add-stdio local-tools npx -y @modelcontextprotocol/server-everything
cargo run -- mcp tools local-tools
cargo run -- mcp call local-tools echo '{"message":"hello"}'
```

### Optional Cloud Learning & Signed Skill Releases
Cloud contribution is **disabled by default**.

```bash
cargo run -- learning status
cargo run -- learning enable
cargo run -- learning preview-queue
cargo run -- learning clear-queue
cargo run -- learning disable

# Verify & install a signed skill release JSON file
cargo run -- learning verify-release ./release.json --publisher-key "$FORGEOS_PUBLISHER_KEY"
cargo run -- learning install-release ./release.json --publisher-key "$FORGEOS_PUBLISHER_KEY"

# Offline rollback to the previously archived version (works without network)
cargo run -- learning rollback-v2 <skill-name>
```

---

## 8. Local Data Locations & Troubleshooting

All local state is stored with private `0600` file / `0700` directory permissions under `${XDG_DATA_HOME:-~/.local/share}/forgeos/`:

| File / Directory | Purpose |
| --- | --- |
| `tool-policy.json` | Per-tool `disabled` / `ask` / `auto` settings |
| `audit.jsonl` | Sanitized agent-loop action & decision audit log |
| `memory.json` | Local episodic, semantic, and learning-evidence records |
| `voice-config.json` | Wake phrase, STT/TTS, and mute settings |
| `learning-config.json` / `contribution-queue.json` | Opt-in contribution setting and pending upload queue |
| `service.sock` / `service.token` | Active background service IPC socket & auth token |
| `skills-v2/` & `skill-drafts-v2/` | User-installed v2 skills (plus `.archive/` for offline rollback) and unpromoted drafts |

**Common issues:**
- *`Could not connect to ForgeOS service`*: start `cargo run -- service serve` first.
- *`Blocked cloud model request`*: your `LLAMA_BASE_URL` is non-loopback; either point to local `127.0.0.1` or pass `--cloud-opt-in`.
- *`Tool '...' is disabled by policy`*: enable it explicitly with `cargo run -- policy set <tool> ask`.
- *`ui.key` / `ui.scroll` error on Wayland*: Wayland restricts synthetic input; AT-SPI2 semantic actions (`ui.snapshot`, `ui.click`, `ui.type`, `ui.focus`, `ui.select`) remain available.
