# Add a runner to ocean-hands that checks each command line before it acts

- worktree: hands-core-1222
- date: 2026-12-22
- time: 15:30 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands core, typed-line safety check
- validation: `cargo test --release --locked -p ocean-hands --lib --test core_run`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`; `cargo fmt --check`; `cargo xtask docs-check`.

`core::Hands` looks at a screen, reads the model's lines, puts each one through the safety rules, asks a person when a rule says so, and only then calls a backend. The only backend is a fake one, and nothing in Ocean calls the crate yet. With no one to ask, the answer is no, and the first line that does not run ends the batch.

`gate::typed_line` checks the whole line typed since the last Return, so a refused command typed in pieces is still refused.
