# #655 — Durable daemon turn admission and cleanup
- date: 2026-12-11
- time: 17:33 UTC
- agent: codex-rt (codex)
- worktree: factory/655-record-daemon-turn-admissions-an-6c9265
- type: fix
- area: platform/ocean-os/crates/ocean-daemon and ocean-agent

Persist admission under the session lease before advisory preparation or Room
task handoff. Room admission stores the trigger and keeps live prompt assembly
under the existing authority checks. Terminal cleanup matches the admitted
session and request, including timeout, cancellation, and dropped execution.

Validation: 26 focused daemon binary tests passed, covering durable admission,
guard/drop cleanup, Room authority and cancellation, and successor-card
durability. Three agent route-selection and refusal tests passed. Locked daemon
test-target compilation, targeted Clippy, and scoped formatting passed. Workspace formatting
reports existing differences in ocean-hashline and ocean-oauth.
