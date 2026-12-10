# Persist exact admitted turn identities (#654)

- date: 2026-12-10
- time: 14:31 UTC
- worktree: factory/654-persist-exact-admitted-turn-iden-4d5896
- agent: codex (codex) on rt-server-1
- type: feature
- area: ocean-core and ocean-agent session lifecycle

Persist the optional latest request marker, exact prompt, timestamps and first
accepted-user checkpoint with the existing session lease and outcome fields.
Startup-only reconciliation interrupts explicitly marked running turns without
changing their transcript or replaying work. No daemon startup or route wiring,
Room authority changes, dependencies or automatic continuation.

Validation (from platform/ocean-os):
- `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery`, `turn_limit_reports_the_outcome_and_persists_the_reply`, `fallback_dispatch_reuses_durable_accepted_user_without_duplication`, and `stop_hook_block_runs_one_continuation_turn_then_stops`: each passed.
- `cargo test --locked -p ocean-core --lib durable_session_turn_serde_compatibility`: passed.
- `cargo check --locked -p ocean-daemon --bin ocean-daemon`: passed.
- `cargo check --locked -p ocean-daemon --tests`: blocked by existing `room_tools.rs` E0308/E0373 on origin/main; intentionally untouched.
- `cargo clippy --locked --no-deps -p ocean-agent -p ocean-core --lib --tests` and changed-file rustfmt checks passed. Workspace format check has unrelated existing differences.
