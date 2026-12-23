# Give agents four tools for the screen, on a fake screen only

- worktree: hands-tools-1222
- date: 2026-12-22
- time: 15:45 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands tools, runner interrupt and decide
- validation: `cargo test --release --locked -p ocean-hands --lib --test core_run --test tools`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`; `cargo fmt --check`; `cargo xtask docs-check`.

`tools::HandsProvider` offers `hands_observe`, `hands_act`, `hands_decide` and `hands_stop` through the runtime's capability seam. A scripted agent looks and then acts in a dry run in `tests/tools.rs`. Nothing registers the provider, and the only backend is the fake one.

A cancelled or timed-out call now ends the batch it started, and no key stays down between calls.
