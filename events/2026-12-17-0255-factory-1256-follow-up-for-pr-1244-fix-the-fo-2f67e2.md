# Fix four Clippy warnings in ocean-providers lib.rs (#1256)

- worktree: factory/1256-follow-up-for-pr-1244-fix-the-fo-2f67e2
- date: 2026-12-17
- time: 02:55 UTC
- agent: qwen4 (codex qwen4-35b-a3b)
- type: lint
- area: ocean-providers/src/lib.rs

Removed four needless borrows flagged by Clippy that blocked the daemon lint
check: `needless_borrow` in `looks_like_quant` (`unwrap_or(&compact)` where
`compact` is already `&str`) and three `needless_borrows_for_generic_args` at
the `model_selection` call sites for the gpt-6.1, kimi-k3.1-pro and glm
catalog arms, which pass `String` values into an `impl Into<String>`
parameter. Behavior is unchanged; no routing or catalog semantics move.

Validation: `cargo clippy -p ocean-providers --all-targets` reports zero
warnings; `cargo test --locked -p ocean-providers --lib --
looks_like_quant_recognizes november_2026_refresh
codex_provider_pins_preserve_gpt_6_1` passes 3/3; rustfmt check clean.
