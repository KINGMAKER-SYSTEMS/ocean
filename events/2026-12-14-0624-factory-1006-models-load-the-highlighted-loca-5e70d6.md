time: 2026-12-14 06:24 UTC
agent: codex-rt
worktree: factory/1006-models-load-the-highlighted-loca-5e70d6
type: feature
area: Ocean TUI model picker

Added the `l` preload key for cold local Ollama routes. The picker names
loaded models on the same endpoint before asking for confirmation, uses the
local daemon operator key for the load request, and polls the model catalog
every three seconds for up to three minutes after acceptance.

Validation: `GIT_CEILING_DIRECTORIES="$TMPDIR" CARGO_BUILD_JOBS=8 cargo test
--locked -p ocean-tui` passed (618 passed, 4 ignored). Git discovery was
bounded so test fixtures inside the worktree would behave as standalone directories.
Also ran `cargo fmt -p ocean-tui -- --check`, `cargo check --locked -p ocean-tui`,
`cargo clippy --locked -p ocean-tui --bin ocean-tui --no-deps`, and
`cargo build --locked -p ocean-tui --release`. The all-targets Clippy run hit
the existing `unused_io_amount` error in the daemon startup test.
