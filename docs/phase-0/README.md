# Phase 0 — Safe Operating Boundary

Phase 0 defines the product and security boundary for desktop capabilities. The CLI now has early consent-gated Linux application launch, read-only AT-SPI observation, and non-executable teaching-trace capture; model-generated plans still do not execute, and UI interaction remains disabled.

## Decisions

- **Initial platform profile:** x86-64 Linux, with Ubuntu 24.04 LTS and GNOME on Wayland as the first validation target.
- **Initial applications:** Firefox and LibreOffice Writer, plus policy-gated `workspace` and `web` tool scopes.
- **Automation preference:** application interfaces and Linux accessibility APIs (AT-SPI2) before image-based or coordinate-driven interaction.
- **Tool authorization:** user-configurable per-tool policy (`disabled`, `ask`, `auto`) stored locally in `tool-policy.json`, defaulting to `ask` or `disabled`.
- **Learning mode:** explicit, visible, user-started teaching only. No background monitoring.
- **Data boundary:** local-only by default; no cloud contribution in the initial product.
- **Skills:** versioned JSON manifests with optional retrieval metadata (`domain`, `tags`, `guidance`), validated against [skill-v1.schema.json](./skill-v1.schema.json) and retrieved dynamically per task.

These are the initial support targets, not a claim that the current prototype already supports them. Other Linux distributions, desktop environments, applications, and packaging formats remain unsupported until tested.

## Specifications

- [Platform scope](./platform-scope.md) — supported profile and initial application boundaries.
- [Permission model](./permission-model.md) — grants, approvals, teaching, cancellation, and retention.
- [Skill format (v1 recipes)](./skill-format.md) — deterministic workflow structure, capability mapping, and validation rules.
- [Skill format v2 (`SKILL.md`)](./skill-format-v2.md) — instruction skill packages, frontmatter schema ([skill-v2-frontmatter.schema.json](./skill-v2-frontmatter.schema.json)), and progressive disclosure.
- [Tool primitive catalog](./tool-primitive-catalog.md) — typed primitives, parameter bounds, risk classification (`low`/`medium`/`high`), and schema ([tool-primitive-catalog.schema.json](./tool-primitive-catalog.schema.json)).
- [Threat model](./threat-model.md) — threats, mitigations, and release-blocking conditions (amended for model-chosen actions, skill injection, and cloud egress).

## Phase 0 acceptance checklist

- [x] Initial OS, desktop environment, and applications selected.
- [x] Permission defaults and user controls specified.
- [x] Version 1 skill manifest schema defined with a valid example.
- [x] Threats mapped to mitigations and acceptance tests.
- [x] Skill format v2 (`SKILL.md`) and tool-primitive catalog schemas specified.
- [x] Risk classification (`low`/`medium`/`high`) and threat model amendments recorded.
- [x] Roadmap updated to distinguish design specifications from later runtime implementation.

## Handoff to Phase 1

Phase 1 must implement the lifecycle and policy boundaries described here before any desktop actions are enabled. Any implementation that cannot enforce the permission model or verify the skill schema must remain in planning-only mode.
