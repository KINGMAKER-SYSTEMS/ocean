# Retry thinking-only round hangs once

- date: 2026-12-12
- time: 10:45 UTC
- agent: codex-rt (codex), factory run ocean-823-4fa467 attempt 1
- worktree: factory/823-retry-a-hung-round-once-even-whe-4fa467
- type: fix
- area: Ocean OS runtime round retry (#823)

Allow one fresh round deadline after a silent or thinking-only hang. Text and
native tool activity block replay. Thinking still blocks retry for other
stream failures.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-runtime --lib hang_` passed all five round-hang tests.
- `cargo test --locked -p ocean-runtime --lib agent_loop::tests:: -- hang_` passed all 28 agent-loop tests.
- `cargo fmt -p ocean-runtime --check` passed.
- `cargo clippy --locked -p ocean-runtime --lib --no-deps` passed.
