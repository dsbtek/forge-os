# ForgeOS Mission

## Mission

ForgeOS helps people automate work on their own computers by retrieving relevant skills for a task, learning reusable workflows, and carrying them out on request. A user can speak or type a task, let ForgeOS retrieve the skills needed to perform it (such as internet browsing, coding, or desktop workflows), and verify the result.

The goal is not to watch people work continuously. ForgeOS should learn only through deliberate, visible teaching or other explicitly enabled inputs, and should keep personal experience under the user's control.

## Product vision

A person should be able to speak or type a request—"Show me how you do this once," or "Browse the web / fix this code"—and have ForgeOS dynamically retrieve the right skills rather than relying only on pre-configured workflows. ForgeOS should understand enough about the task and current state to adapt to small differences, pause when it is uncertain, and show what it did.

## Guiding principles

1. **User-directed learning.** Teaching is explicit, visible, and easy to stop. No covert recording, keylogging, or background observation.
2. **Local-first privacy.** Keep demonstrations, personal memory, and task history on the user's device by default. Sharing requires separate, informed opt-in.
3. **Actions require authority.** Use narrowly scoped app and tool permissions governed by user-configurable policies (`disabled`, `ask` for human-in-the-loop approval, or `auto` when explicitly toggled by the user). Ask before consequential, destructive, financial, or externally visible actions by default.
4. **Verify, don't assume.** Define evidence of success for each task. Report partial completion or uncertainty honestly rather than claiming success from an attempted action.
5. **Human control.** The user can preview, pause, cancel, inspect, edit, and delete learned workflows and task records.
6. **Reusable, inspectable skills.** Convert demonstrations into understandable workflows with declared prerequisites, permissions, and verification steps—not opaque recordings to replay blindly.
7. **Safe improvement.** Test changes against representative tasks before activating them; preserve a known-good workflow and provide rollback.
8. **Useful without the cloud.** Core learning and execution should continue to work locally when cloud services are unavailable or disabled.

## What ForgeOS should do

- Accept a task via typed text or optional voice-to-text input, identify the intended outcome, and optionally respond via text-to-voice.
- Launch an approved application or connect to an already-running one.
- Dynamically retrieve matching skills from the local library (e.g., browsing, coding, or application workflows) and check their prerequisites.
- Explain the planned actions and honor the user's configured tool-approval policy (human-in-the-loop confirmation or explicit auto-execution).
- Execute through supported application interfaces, with visible progress and a stop control.
- Verify the resulting application or system state using evidence appropriate to the task.
- Save a user-approved workflow as a versioned skill that can be inspected and refined.

## What ForgeOS should not do

- Observe or record the desktop without an explicit teaching session.
- Treat screenshots, keystrokes, prompts, or application data as shareable by default.
- Execute arbitrary commands, expand permissions, or perform sensitive actions merely because a model or learned workflow requests them.
- Claim that a task succeeded without checking its outcome.
- Send private memories or raw demonstrations to a remote service by default.

## First product milestone

Deliver a local prototype that lets a user explicitly teach one bounded workflow in a supported desktop application, inspect and save the resulting skill, then ask ForgeOS to launch that application, perform the task with visible progress, and verify a concrete result. The prototype should pause for confirmation before any action outside its approved scope.

## Success

ForgeOS is succeeding when users can delegate repeatable computer tasks with less effort while retaining meaningful control over what the agent observes, remembers, and does. Measure verified completion, recovery, user intervention, unsafe-action prevention, and privacy-policy compliance—not the volume of recorded activity.

See the [roadmap](./roadmap.md) for staged delivery and [techstach](./techstach.md) for the proposed implementation stack.
