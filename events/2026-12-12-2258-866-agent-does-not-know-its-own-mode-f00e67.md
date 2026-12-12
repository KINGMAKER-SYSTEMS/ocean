# Add the serving model to turn context

- date: 2026-12-12
- time: 22:58 UTC
- worktree: factory/866-agent-does-not-know-its-own-mode-f00e67
- agent: codex-rt (codex)
- type: fix
- area: ocean-os agent system context (#866)

## Change

Build the system prompt from the serving provider attempt's resolved route.
Include the mesh peer and distinguish automatic native CLI model selection
from an explicit model request. Cover pre-stream fallback and a model switch
in the same session with a scripted provider.

## Validation

- `cargo test --locked -p ocean-agent --lib serving_route_system_prompt`
- `GIT_CEILING_DIRECTORIES="$TMPDIR" cargo test --locked -p ocean-agent --lib system_prompt::tests`
- `cargo clippy --locked -p ocean-agent --tests` and targeted Rust formatting.
