# Issue #833 — provider round idle and total timeouts

- worktree: `factory/833-a-slow-model-reply-is-cut-off-at-de7e36`
- date: 2026-12-12
- time: 17:34 UTC
- agent: codex-rt (codex)
- type: code
- area: Ocean OS provider streaming, runtime round replay, and daemon configuration
- validation: `cargo test --locked -p ocean-runtime --test round_retry`, `cargo test --locked -p ocean-daemon --test terminal_provider_error -j 4`, and focused runtime, protocol, and Agent checks

Keep actively streaming replies alive under a configurable 30-minute default ceiling. Replay one interrupted model round using its original provider context and completed tool results. Report idle stalls and total ceilings separately.
