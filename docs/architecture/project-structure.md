# ForgeOS Project Structure

The project is organized by responsibility so the model can propose work without owning desktop permissions or application execution. The CLI, configuration, local model client, planning validation, placeholder skill catalog, explicitly confirmed Linux application launcher, consent-gated read-only AT-SPI observation, and reviewed local teaching-trace drafts are implemented. UI interaction and executable skill authoring remain future work.

## Current Rust layout

```text
src/
├── main.rs                 # Process entry point and configuration bootstrap
├── cli.rs                  # CLI commands and output formatting
├── config.rs               # Environment and model-server settings
├── desktop/
│   ├── mod.rs              # Allow-listed launch targets and platform dispatch
│   ├── linux.rs            # Fixed Linux executable/argument mappings
│   └── linux/
│       └── accessibility.rs # Consent-gated AT-SPI observation and teaching capture
├── skills/
│   ├── mod.rs
│   ├── catalog.rs          # Declared operations; none execute yet
│   └── teaching.rs         # Reviewable, non-executable local trace drafts
├── model/
│   ├── mod.rs
│   ├── client.rs           # Local OpenAI-compatible HTTP client
│   └── protocol.rs         # Request/response wire types
├── planning/
│   ├── mod.rs
│   ├── plan.rs             # Typed planning proposal
│   └── prompt.rs           # Planning-only system prompt
├── policy/
│   └── mod.rs              # Plan shape and app/operation checks
```

## Intended growth

Add these modules only when their corresponding phase is implemented:

```text
src/
├── desktop/
│   ├── mod.rs              # Typed adapter interface; no model-provided commands
│   ├── linux.rs            # Linux adapter composition and allow-listed launcher
│   └── linux/
│       ├── accessibility.rs # AT-SPI2 observation; interaction remains future work
│       ├── firefox.rs      # Firefox-specific operations
│       └── writer.rs       # LibreOffice Writer-specific operations
├── skills/
│   ├── manifest.rs         # Versioned JSON manifest types
│   ├── validation.rs       # Schema and semantic validation
│   └── registry.rs         # Local skill listing and versioning
├── policy/
│   ├── capabilities.rs     # Capability declarations and grants
│   └── approvals.rs        # Per-task confirmation decisions
├── storage/
│   ├── mod.rs
│   └── sqlite.rs           # Local metadata and user-controlled task history
└── verification/
    ├── mod.rs
    └── checks.rs           # Observable task-specific success checks
```

Integration tests should live in `tests/`; test fixtures should use synthetic pages and documents without real user data. Keep platform-specific code under `desktop/<platform>` and expose a narrow, typed interface to the rest of the agent.

## Dependency direction

```text
CLI -> task orchestration -> planning + policy -> model client
                                  |
                                  +-> skills -> desktop adapters -> applications
                                  +-> verification
                                  +-> local storage
```

The model client has no dependency on desktop adapters. The policy layer authorizes every proposed operation independently of model output. Desktop adapters accept only validated operations with scoped approvals; they do not accept arbitrary shell text.

## Configuration and secret handling

- Local developer settings belong in `.env`, which is ignored by Git.
- `.env.example` documents supported variable names without credentials.
- `LLAMA_BASE_URL` defaults to loopback; non-loopback HTTP is rejected.
- `LLAMA_MODEL` defaults to the documented `general-assistant` virtual agent.
- `API_KEY` is optional and sent only as a bearer token to the configured model server.
- The launcher removes `API_KEY` from launched application environments.
- Never print API keys, include them in errors, or serialize them in debug output.
