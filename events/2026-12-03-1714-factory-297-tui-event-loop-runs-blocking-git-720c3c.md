# Poll TUI Git status in the background

- worktree: `factory/297-tui-event-loop-runs-blocking-git-720c3c`
- date: 2026-12-03
- time: 17:14 EST
- agent: codex
- type: bugfix
- area: `platform/ocean-os/crates/ocean-tui/src/shell/`
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui git_status`, TUI Clippy, check, and release build stopped before compilation because Cargo could not resolve `static.crates.io` to fetch `adler2 v2.0.1`. All three regression tests passed in an isolated offline harness using the extracted polling code and Tokio 1.52.3. The Git test also passed directly with `rustc --edition 2021 --test`. Rustfmt passed for the changed files. The crate-level format check reproduced the baseline diff in `slash.rs`.

Move the startup and periodic branch-status polls off the event loop. Keep one
poll in flight and apply its completion through an action only for the current
workspace generation. Pass `--no-optional-locks` on the Git commands so polling
does not refresh the index while the agent may be writing it.
