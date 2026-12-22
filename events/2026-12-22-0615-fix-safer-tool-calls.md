# Clear stop reason for repeats, text tool calls from local models, leaner tool lists

- worktree: fix/safer-tool-calls
- date: 2026-12-22
- time: 06:15 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os agent loop, local model tool calls (#2179)
- validation: `cargo test --locked -p ocean-protocol --lib`; `-p ocean-runtime` (`--lib capability`, `agent_loop_e2e`, `artifact_spill_wiring`, `browser_tools_stub`, `m2a_characterization`, `required_args_guard`); `-p ocean-agent --lib`; `-p ocean-tui`; `-p ocean-daemon --bins turns_from_detail`.

A turn the repeat guard ends now reports `"repeat"` instead of `"max_turns"`. Tool calls that a model on a local route writes as plain text are read and run through the normal checks. On local and small-context routes, browser tools are left out of the request while no browser engine is built in.
