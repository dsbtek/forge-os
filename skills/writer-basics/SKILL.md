---
format_version: 2
name: writer-basics
version: 1.0.0
description: Launch LibreOffice Writer and inspect document windows to draft or review text documents.
platforms: [linux]
applications: [libreoffice-writer]
capabilities: [app.launch, ui.observe]
risk_level: medium
dependencies: [desktop-app-basics]
provenance:
  author: bundled
  source: bundled
  created: "2026-12-24"
---

## When to use
Use when the user asks to open LibreOffice Writer or prepare a document workflow in Writer.

## Procedure
1. Launch `libreoffice-writer` through `app.launch`.
2. Call `ui.observe` on `libreoffice-writer` to verify that the document window is active and check for startup dialogs.
3. If the user asks to enter text or save a file, ensure the corresponding input/save tools are enabled in policy and confirm the target path first.
4. Call `task.complete` once the requested Writer state is confirmed.

## Tips and pitfalls
- A document recovery dialog can appear after an unclean shutdown; pause and ask the user before dismissing it (see `references/dialogs.md`).
- Never overwrite an existing document without explicit user confirmation.

## Success criteria
- LibreOffice Writer's active window is observed and reflects the requested document state.
