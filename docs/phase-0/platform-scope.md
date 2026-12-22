# Phase 0 Platform Scope

## Initial support profile

| Area | Initial target | Status |
| --- | --- | --- |
| Operating system | x86-64 Linux | Initial target |
| Distribution | Ubuntu 24.04 LTS | Reference validation environment |
| Desktop | GNOME on Wayland | Reference session |
| Applications | Firefox and LibreOffice Writer (`workspace` and `web` scopes for tool-policy skills) | Initial application and tool allowlist |
| Inference | Local OpenAI-compatible `llama.cpp` server | Required for local model-backed planning and `all-minilm-l6-v2` embeddings |
| Network | Local operation; network access only when a specific app task requires it | No cloud learning in the MVP |

This is a deliberately narrow validation profile. It does not imply compatibility with every Linux distribution, desktop environment, display server, app packaging format, or application version. Add support only after platform-specific launch, observation, action, and verification tests pass.

## Application boundaries

### Firefox

Initial workflows may launch Firefox and interact with a user-approved page or task. Page content, extensions, downloads, and navigation results are untrusted. A web page cannot grant ForgeOS new permissions or change the user's task.

- Use an explicit URL supplied by the user or a reviewed skill.
- Do not submit forms, make purchases, send messages, change account settings, or upload files without fresh user approval.
- Do not read browser history, cookies, saved passwords, or other profile data as part of a task.
- Downloads are disabled unless the user approves the source and destination for that task.
- Do not persist page text, screenshots, or URLs containing sensitive query parameters as task history by default.

### LibreOffice Writer

Initial workflows may create or edit a document selected or explicitly requested by the user.

- Do not search or open arbitrary documents to find task context.
- Confirm the target document and save location before writing.
- Require approval before overwriting, deleting, exporting, or sharing an existing document.
- Verify saved output by checking the requested path and, where possible, reopening or reading only the task-created output.
- Do not retain document contents in task history unless the user explicitly saves them as part of a skill.

## Automation requirements

- Prefer application APIs and accessible UI elements exposed through Linux accessibility services such as AT-SPI2.
- Launch only registered desktop applications through configured desktop-entry identifiers; do not construct shell commands from model output.
- Avoid global keyboard/mouse capture. Wayland's security restrictions are expected and must not be bypassed.
- If an operation requires screen capture or coordinate-based input, keep it unavailable by default and gate any later implementation behind explicit, per-session permission.
- Detect the active application and verify relevant state before acting. If the expected interface is missing or ambiguous, stop and ask.

## Explicitly out of scope for the first profile

- Windows, macOS, X11, remote desktops, headless sessions, and unvalidated Linux desktop environments.
- Unattended/background observation, continuous screenshot capture, or keylogging.
- Arbitrary shell or terminal execution, browser profile inspection, credential access, and cross-application file discovery.
- Unreviewed application installation, extension installation, or privilege elevation.
- Cloud upload of demonstrations, memories, screenshots, or execution traces.

## Expansion gate

An OS or application becomes supported only after it has a maintained adapter and tests for launch, accessibility/state detection, allowed actions, cancellation, error recovery, and task-specific verification. Unsupported configurations must fail with a clear message rather than silently switching to a less safe control method.
