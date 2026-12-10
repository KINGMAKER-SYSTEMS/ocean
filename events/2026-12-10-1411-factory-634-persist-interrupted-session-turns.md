# Durable interrupted session turns (#634)

- date: 2026-12-10
- time: 14:11 UTC
- worktree: factory/634-persist-and-expose-interrupted-s-912bfa
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: ocean-agent session persistence; ocean-core detail DTO; ocean-daemon admission/startup/projection

Persist the latest admitted turn's exact request identity, start/finish times and
accepted-user checkpoint boundary under the existing session operation lease.
Ordinary, legacy and Room entry points persist before execution/asynchronous ACK;
matching terminal outcomes, timeout/cancellation and abandoned-task cleanup finish
only their own marker. Delayed cleanup cannot overwrite a successor's outcome.

Startup recovery runs after listener acquisition and before intake, changes only
explicit durable unfinished markers to `interrupted` / `daemon_restarted`, and
preserves available transcript and fixed diagnostic context. Repeated recovery is
a no-op; completed and historical unmarked sessions are unchanged. Detail projects
the durable identity/failure even without a live request registry or accepted user
row. Room authority, Room run recovery and Observatory recovery remain unchanged;
no parallel execution records or continuation/updater behavior were added.

The focused daemon tests initially exposed two existing fixture compilation errors
in room_tools.rs: RunTracker's now-optional sequence arguments and a handler closure
missing `move`. Repair only those three test lines to enable isolated verification.

Validation (from platform/ocean-os, locked dependencies, isolated scratch caches):

- `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery`: 1 passed;
  tests transcript preservation, exact identity, boot idempotence, historical and
  completed sessions, and stale terminal identity versus a successor.
- `cargo test --locked -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply`: 1 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon turns_from_detail`: 4 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon agent_turn_`: 6 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon legacy_prompt_terminal`: 7 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon actual_room_success_releases_capacity`: 1 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon abort_before_first_poll_restores_room_capacity`: 1 passed.
- `cargo fmt -p ocean-core -p ocean-agent -p ocean-daemon -- --check`: passed.
- Focused agent/daemon Clippy completed successfully with existing warnings; no
  dependency/lockfile changes. Final-head checks repeat the recovery/projection
  fixtures, formatting, and focused Clippy including ocean-core.
- `git diff --check`: passed. Scope review excludes private components, credentials,
  deployment, workflow changes, provider use and externally visible operations.
