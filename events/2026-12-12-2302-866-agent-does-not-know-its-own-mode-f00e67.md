# Resolve the serving model prompt conflicts

- date: 2026-12-12
- time: 23:02 UTC
- worktree: factory/866-agent-does-not-know-its-own-mode-f00e67
- agent: codex-rt (codex)
- type: fix
- area: ocean-os agent system context (#866)

## Change

Keep main's effective model and host guidance alongside the per-attempt
serving route and native CLI model selection wording. Reconcile the crate index.

## Validation

With `GIT_CEILING_DIRECTORIES="$TMPDIR"` set:

- `cargo test --locked -p ocean-agent --lib system_prompt::tests` — 31 passed.
- `cargo test --locked -p ocean-agent --lib serving_route_system_prompt` — 3 passed.
- `cargo test --locked -p ocean-agent --lib turn_model_context` — 1 passed.
- `cargo clippy --locked -p ocean-agent --tests` — passed with warnings.
- `rustfmt --check --edition 2021 crates/ocean-agent/src/system_prompt.rs` — passed.
