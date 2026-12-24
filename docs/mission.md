# ForgeOS Mission

**ForgeOS — Local AI. Practical Autonomy.**
*Your intelligent desktop agent. Plan. Act. Verify. Learn.*

## Mission

ForgeOS is a local-first desktop agent that completes tasks on your computer by applying **skills**: reusable know-how for applications and kinds of work. You ask for an outcome. ForgeOS then:

1. selects the skills that fit,
2. opens or attaches to the right application,
3. works through the task step by step, using a small set of permission-controlled tools, and
4. shows evidence that the result was actually achieved.

ForgeOS does not depend on a pre-recorded script for every task. It combines general skills (how to operate desktop applications) with specific skills (how a particular app or job works) to handle tasks it has never seen in exactly that form. It also gets better as its skill library grows.

## Product vision

A person should be able to say **"Hey Forge"** or type a request, without opening a window first, and have ForgeOS get on with the work:

- "Open LibreOffice Writer and draft a cover letter from my notes."
- "Find the export setting in this app and save the report as PDF."
- "Organize my Downloads folder by file type."
- "What are you working on?" / "Show me the current task." / "Open the skills manager."
- "Stop." / "Switch to typing."

ForgeOS is **ambient, not intrusive**:

- A lightweight overlay shows when it is listening, thinking, working, asking for approval, or done.
- A full control center (Home, Tasks, Skills, Memory, Learning, System, Settings) opens on demand by voice, keyboard shortcut, or system tray.
- Closing a window never silently cancels work.
- For ambiguous or high-impact requests, ForgeOS asks a clarifying question or requests approval instead of guessing.

## Core concepts

| Concept | What it is |
| --- | --- |
| **Skill** | A versioned, inspectable package (`SKILL.md` plus optional resources) that explains when it applies, how to approach the task, app-specific tips, which capabilities it needs, and how to recognize success. A skill guides the agent. It cannot grant itself permissions. |
| **Tool primitive** | A small, typed action enforced by the Rust runtime: launch an app, read the app's accessibility tree, click, type, press keys, take a screenshot. Later also browser, shell, file, network, and MCP tools. Each primitive has a scope and a user-configurable policy. |
| **Agent loop** | The bounded cycle the agent repeats until the task is done, it runs out of budget, the user stops it, or it needs to ask. Each step is shown to the user (**Planning task → Selecting skills → Executing actions → Verifying results**): it observes the app state, reasons with the loaded skills, proposes one action, checks policy, acts, and observes again. |
| **Verification** | Success checks declared by a skill or derived from the task. The runtime runs them independently of what the model believes happened. |
| **Memory** | Local, inspectable records: the current task, past runs, facts the user has approved, and the skills themselves. Memory informs the agent but never overrides policy. |

## Guiding principles

1. **Skills guide; policy decides.** The model may choose any action within the tool primitives and scopes the user has granted. What is allowed is decided by deterministic runtime policy (`disabled`, `ask` for human approval, or `auto` only when the user explicitly enables it), never by a prompt, a skill, or application content.
2. **Model output is untrusted.** Model responses, skills, web pages, application text, and memory are data, not authority. They cannot expand permissions, change policy, or redefine success.
3. **Actions require authority.** Ask before consequential, destructive, financial, account, permission-changing, or externally visible actions by default. A wake phrase alone is never authorization.
4. **Verify, don't assume.** Separate attempted actions from confirmed outcomes. Report partial completion or uncertainty honestly.
5. **Human control.** The user can stop listening, interrupt speech, pause, cancel, preview, inspect, edit, and delete tasks, memory, and skills at any time.
6. **Local-first privacy.** Demonstrations, screenshots, private memory, and task history stay on the device by default. Cloud models and cloud learning are explicit opt-ins, with a visible notice of what data leaves the machine.
7. **Useful without the cloud.** Core voice/text interaction, skill use, execution, and verification keep working locally when cloud services are unavailable or disabled.
8. **Ambient, not intrusive.** No window is required to use ForgeOS. It stays quiet and light on resources when idle.
9. **Inspectable, versioned skills.** Skills are understandable documents with declared capabilities, inputs, outputs, tests, and provenance. They are immutable per version and can be rolled back.
10. **Learning is evidence-based.** An execution trace is not automatically a trusted lesson. New or changed skills are reviewed and tested before they become active.
11. **Cloud learning is optional.** Contribution is off by default. Downloading approved skill updates never requires contributing data.
12. **Cross-platform by design, Linux first.** OS-specific capabilities sit behind adapters. The first supported profile is Linux with AT-SPI accessibility, and unsupported platform features are reported honestly.
13. **No covert observation.** ForgeOS observes only the target application during an active task or an explicit teaching session. It never runs background screen recording or keylogging.

## What ForgeOS should do

- Accept a task by typing, by voice (after a local wake word or push-to-talk), or from the control center, and work out the intended outcome.
- Retrieve relevant skills from the local library and check their prerequisites and required capabilities.
- Launch an approved application or attach to one already running.
- Run the agent loop with visible progress, a stop control, and step, time, and cost budgets.
- Apply the user's tool policy to every action and ask for approval where required.
- Prefer semantic app interfaces (accessibility trees, app APIs). Use screenshot or vision control only when the user has enabled it.
- Verify the resulting app or system state and report one of: verified success, partial completion, or a specific failure.
- Optionally reply by voice, and let the user interrupt it.
- After a successful run, offer to save or refine a skill, which the user reviews before it is activated.

## What ForgeOS should not do

- Observe or record the desktop, microphone, or keyboard outside an active task, voice session, or teaching session.
- Stream ambient microphone audio anywhere before the wake word, or keep raw audio by default.
- Act outside the granted tool primitives and scopes, or let a skill, model, memory, or app content raise its own permissions.
- Execute high-risk actions unattended without appropriate authorization.
- Claim success without checking the outcome.
- Send screenshots, private memory, raw demonstrations, prompts, or documents to a cloud model or cloud service by default.
- Retrain model weights automatically, or let skills modify themselves into trusted versions without review.

## How skills are created

- **Bundled starter skills**: general desktop-operation skills and skills for the first supported applications.
- **Written by hand**: plain `SKILL.md` documents that anyone can read and edit.
- **Drafted from successful runs**: ForgeOS proposes a skill from a verified task, and the user reviews it before saving.
- **Teach mode (optional)**: the user demonstrates a flow in a visible, bounded session, which becomes reference material for a draft skill.
- **Signed skill packs (later)**: installed from a registry after signature, compatibility, and local policy checks.

## First product milestone

A user gives ForgeOS a natural-language task in a supported Linux desktop application through the CLI. ForgeOS must then:

- retrieve relevant skills,
- launch the application,
- complete a multi-step task using **generic** accessibility primitives (not a skill written for that exact task),
- show stoppable progress and ask for approval where policy requires it,
- report a verified result, and
- keep an inspectable local record.

After that, the runtime moves into a background service with local IPC. Voice, the ambient overlay, and the control center are built on top of that stable runtime.

## Success

ForgeOS is succeeding when users can hand off real computer tasks, including ones no skill was written for specifically, with less effort while keeping meaningful control over what the agent observes, remembers, and does. We measure:

- verified completion rate, including on unseen tasks
- false-success rate
- recovery and cancellation behavior
- user interventions
- steps and time per task
- permission-policy and privacy-policy violations
- wake-word false activations and voice latency
- idle resource use

We do not measure the volume of recorded activity. Baselines come before numeric targets.

See the [roadmap](./roadmap.md) for staged delivery, [techstack](./techstack.md) for the implementation stack, and the [technical design document](./ForgeOS_Technical_Design_Document.md) for detailed subsystem design.
