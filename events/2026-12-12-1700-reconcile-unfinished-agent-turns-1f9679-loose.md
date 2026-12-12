date: 2026-12-12
time: 17:00 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
type: review-fix
area: ocean-agent startup recovery
worktree: factory/829-reconcile-unfinished-agent-turns-1f9679
validation: `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery` (3 passed); `cargo test --locked -p ocean-agent --lib load_resumable` (9 passed); `cargo test --locked -p ocean-daemon --test startup_bind` (2 passed); `cargo fmt -p ocean-agent --check` and `cargo clippy --locked -p ocean-agent --lib --tests --no-deps` passed (existing warnings).

Accepted the loose-legacy-copy finding: recovery now includes top-level JSON files in the same alias-deduplicated winner selection as bucket files. Extended the existing regression to preserve both the newer settled transcript (including its extra message) and stale bucket bytes without writes or duplicate cleanup; the test reproduced deletion of the loose winner before the fix. Startup tests confirm a competing process cannot interrupt live work. No dependency, Room/Observatory authority, or event-publication changes.
