time: 2026-12-14 19:02 UTC
agent: codex-rt
worktree: factory/1007-models-add-a-local-model-from-th-551afa
type: feature
area: Ocean local model picker

Added a download form to the Local group in `/models`. The picker defaults
to the first verified Ollama peer and maximum context, polls the daemon's
job every two seconds, and refreshes the catalog after completion. Machine
options include empty Ollama peers and this machine.

Validation: `GIT_CEILING_DIRECTORIES="$TMPDIR" cargo test -p ocean-tui -j 4`
passed (621 passed, 4 ignored). The Git ceiling isolates scratch fixtures
from the parent checkout. `cargo test --locked -p ocean-daemon --bin
ocean-daemon model_pull -j 4` passed (20 tests). Targeted rustfmt, Clippy,
the TUI compile check, and the TUI release build passed.
