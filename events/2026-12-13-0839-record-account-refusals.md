# Record account refusals from real provider turns

- date: 2026-12-13
- time: 08:39 EST
- worktree: factory/885-record-account-refusals-and-reco-8da16a
- agent: codex
- type: feat
- area: platform/ocean-os/crates/ocean-protocol, platform/ocean-os/crates/ocean-agent

Add an optional protocol observer that classifies durable account refusals from
existing pre-stream and streamed provider errors, including retry wrappers,
without another provider request. Completed responses clear applicable state;
transient limits, server errors, policy failures, cancellation, and incomplete
streams do not alter readiness.

Agent inference, one-shot completion, and compaction attach the canonical
provider identity and actual attempted credential. Persistence uses the
credential-scoped provider store on a blocking thread and remains fail-open.

Validation: focused `ocean-protocol` readiness unit and loopback integration
tests, plus `cargo check --locked -p ocean-protocol -p ocean-agent`.
