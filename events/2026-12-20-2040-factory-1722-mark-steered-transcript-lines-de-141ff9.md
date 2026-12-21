# Require active turn ID for steers and scope late TurnAccepted settlement

- worktree: factory/1722-mark-steered-transcript-lines-de-141ff9
- date: 2026-12-20
- time: 20:40 UTC
- agent: ocean-antigravity
- type: fix
- area: ocean-tui steer correlation & turn settlement (#1722, part of #1699)
- validation: `cargo test --locked -p ocean-tui steering_delivered`; `cargo test --locked -p ocean-tui steer`; `cargo test --locked -p ocean-tui turn_accepted`; `cargo test --locked -p ocean-tui turn_finished`; `cargo test --locked -p ocean-tui ack`; `cargo check --locked -p ocean-tui`; `cargo fmt --check -p ocean-tui`.

Gated `Action::Steer` in `App` on both `self.session_id` and `self.active_request_id`, falling back to the follow-up queue when no active turn ID has been acknowledged or observed yet so unscoped steers cannot land in a successor turn's inbox. Preserved newer active observed turns (`has_newer_active_observed_turn`) across delayed finish-before-ACK `TurnAccepted` handling in `ChatComponent` and `App`, while settling prior-turn pending steers when a distinct `TurnStarted` arrives. Added regression tests in `app/tests/steering_delivered.rs` and updated `platform/ocean-os/crates/ocean-tui/AGENTS.md`.
