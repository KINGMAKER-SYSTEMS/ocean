# App interrupt-and-send state machine (#1728)

worktree: factory/1728-wire-app-interrupt-and-send-stat-d21c23
date: 2026-12-19
time: 09:57 UTC
agent: ocean-codex
type: fix
area: Ocean OS / ocean-tui

App now retains a binding-fenced replacement prompt while requesting turn
cancellation. Authoritative turn settlement submits it through Chat's existing
interrupt-send helper without draining queued prompts. Pre-ACK first-session
binding preserves the replacement; internal cancellation requests no longer
masquerade as a plain stop that would discard it. Explicit stops, new/resumed
sessions, binding switches, and nonterminal cancellation failures clear it.
Removed the helper's dead-code allowance and documented the owning contract.

Added eight app regressions covering direct and keyboard entry, cancellation
acknowledgement versus terminal settlement, both pre-ACK request-id paths,
finish-before-ACK, definite send failure, idle activity/compact sync, lifecycle
cleanup, cancellation failures, stale binding generations, and idle submission.

Validation (from platform/ocean-os):
- `cargo check --locked -p ocean-tui` — passed.
- `cargo test --locked -p ocean-tui shell::app` — 194 passed with
  `GIT_CEILING_DIRECTORIES="$TMPDIR"`; the required in-worktree TMPDIR would
  otherwise make an existing non-repository Git fixture discover this checkout.
- `cargo test --locked -p ocean-tui begin_interrupt_send_submission` — 2 passed.
- `rustfmt --check --edition 2021 crates/ocean-tui/src/shell/app.rs crates/ocean-tui/src/shell/components/chat.rs` — passed.
- `cargo build --locked -p ocean-tui --release` — passed.
- `cargo clippy --locked -p ocean-tui --bin ocean-tui --tests -- -D warnings` —
  blocked by existing findings in unchanged client.rs:542
  (`manual_is_multiple_of`), workflow_graph.rs:315 (`collapsible_match`), and
  daemon_boot.rs:735 (`unused_io_amount`). No unrelated lint repairs included.
- Full crate/workspace tests intentionally left to CI under the run's scope rules.
