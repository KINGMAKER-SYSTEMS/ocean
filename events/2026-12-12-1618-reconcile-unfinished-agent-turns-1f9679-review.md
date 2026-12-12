# Issue #829 — pre-push review repairs

- worktree: `factory/829-reconcile-unfinished-agent-turns-1f9679`
- date: 2026-12-12
- time: 16:18 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol), studio, attempt 3
- type: fix
- area: ocean-agent recovery/persistence; ocean-daemon custody and SDK projection

Fixed all six distinct findings (the review list repeats each twice). Recovery resolves aliases and authoritative copies once, queues only unfinished winners, and isolates broken buckets without weakening normal resume. Duplicate cleanup preserves aliased transcripts. Store custody survives runtime teardown until process exit. SDK turns share the active-turn registry snapshot. Recovery tests now assert errors and persisted outcomes. Room/Observatory authority, replay and terminal-event publication are unchanged.

Validation from `platform/ocean-os/` with supplied scratch paths:
- `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery` — 3 passed; `cargo test --locked -p ocean-agent --lib load_resumable` — 9 passed.
- `cargo test --locked -p ocean-agent --lib save_removes_orphaned_duplicate_session_files_across_buckets`; `cargo test --locked -p ocean-agent --lib save_preserves_success_when_duplicate_discovery_fails` — 1 passed each.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon turns_from_detail` — 6 passed; `cargo test --locked -p ocean-daemon --bin ocean-daemon durable_session_detail` — 3 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon session_store_custody_survives_runtime_teardown` — passed, including child; `cargo test --locked -p ocean-daemon --test startup_bind` — 2 passed, competing daemon preserves live session bytes.
- `cargo clippy --locked -p ocean-agent -p ocean-daemon --all-targets` — passed with existing warnings; `cargo fmt -p ocean-agent -p ocean-daemon -- --check` — passed.
