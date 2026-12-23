# Time each part of a computer-control step

- worktree: hands-bench-1222
- date: 2026-12-22
- time: 15:55 UTC
- agent: Claude Opus 5.6
- type: tooling
- area: ocean-os ocean-hands benchmark
- validation: `cargo test --release --locked -p ocean-hands --lib --test core_run --test tools`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`; `cargo bench --locked -p ocean-hands --bench steps`; `cargo fmt --check`; `cargo xtask docs-check`.

`benches/steps.rs` sends three requests through the real runner and safety rules on a pretend app and prints six clocks, p50 and p95, for a model that answers at once and for any OpenAI-compatible server. The first tables, with two local models, are in `crates/ocean-hands/benches/results/`.

Ocean's own part of a step took well under a millisecond. Almost all the time is waiting for the model.
