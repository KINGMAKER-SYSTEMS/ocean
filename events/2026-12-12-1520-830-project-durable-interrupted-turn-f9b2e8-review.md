# Durable turn projection review fixes (#830)

- date: 2026-12-12
- time: 15:20 UTC
- worktree: factory/830-project-durable-interrupted-turn-f9b2e8
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: platform/ocean-os/crates/ocean-agent, platform/ocean-os/crates/ocean-daemon

Addressed all three distinct review findings (each was reported twice): durable
finished IDs now fall back only when the request has no registry entry; history
capping and manual prefix compaction remap or clear the accepted-user checkpoint;
and durable cancellation recognizes the writer's `failed`/`cancelled` pair.
Regressions cover live-to-terminal settlement, repeated capping, compacted and
removed checkpoints, and cancellation persisted through the real writer.

Validation from `platform/ocean-os`, using `.factory-scratch` build/cache/temp paths:

- `cargo test --locked -p ocean-agent --lib cap_session_history`: 6 passed.
- `cargo test --locked -p ocean-agent --lib compact_session_replaces_transcript_with_summary_and_protected_window`: 1 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon turns_from_detail`: 5 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon durable_session_detail`: 3 passed.
- `cargo fmt --check -p ocean-agent -p ocean-daemon`: passed.
- `cargo clippy --locked -p ocean-agent --lib -p ocean-daemon --bin ocean-daemon`: passed with existing warnings outside changed lines.

No dependency, schema, workflow, container, deployment or live-provider changes.
