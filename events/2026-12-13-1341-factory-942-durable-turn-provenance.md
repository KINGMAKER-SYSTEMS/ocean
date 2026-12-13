time: 2026-12-13 13:41 EST
agent: codex
worktree: factory/942-record-durable-turn-provenance-a-6934f8
type: feature
area: Ocean durable session turn recovery

Recorded durable turn origin, cwd, named-agent provenance, and owed restart continuations while preserving legacy session compatibility. Startup recovery now selects one authoritative session copy, atomically settles interrupted markers with any continuation debt, and excludes Room and continuation-origin work from retries. Daemon admissions persist provenance and Room work cards carry the Room origin.
Validation: `cargo fmt -p ocean-agent -p ocean-daemon`; `OCEAN_MODEL=fake-ok cargo test --locked -p ocean-agent --lib durable_turn` (3 passed); `OCEAN_MODEL=fake-ok cargo test --locked -p ocean-daemon --bin ocean-daemon interrupted_room_work_card_is_not_continued` (1 passed).
