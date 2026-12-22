# Show where a computer-control step spends its time

- worktree: hands-speed-1222
- date: 2026-12-22
- time: 18:45 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands
- validation: `cargo test --locked -p ocean-hands --lib --test core_run --test tools`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`; `cargo bench --locked -p ocean-hands --bench steps`, also with `--no-instant`; `cargo fmt --check`; `cargo xtask docs-check`.

The step speed test now prints how long each part took by itself instead of the time since the start, plus the first action and the whole request. It has all five of Freefall's requests (`answer` and `find` are new), a `--no-instant` switch, and a list of eleven command lines whose safety outcome (never, asks, free) must stay the same. A changed outcome fails the run.

Not included: the time to hear a spoken request, because speech is not part of this crate, and switches for speed-ups that do not exist yet. Each speed-up adds its own.
