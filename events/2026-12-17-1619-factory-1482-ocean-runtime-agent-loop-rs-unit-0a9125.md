# Unit-test essential_tool in ocean-runtime agent_loop.rs (#1482)

- worktree: factory/1482-ocean-runtime-agent-loop-rs-unit-0a9125
- date: 2026-12-17
- time: 16:19 UTC
- agent: glm-studio (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-runtime
- validation: `cargo test --locked -p ocean-runtime --lib
  essential_tool` (1 passed), run from platform/ocean-os;
  `cargo fmt --check -p ocean-runtime` clean.

Added `essential_tool_covers_exactly_the_six_core_names` to the existing
`mod tests` of `crates/ocean-runtime/src/agent_loop.rs`, calling
`essential_tool` directly: the six lowercase names read/bash/edit/write/
glob/grep return true; `Read` (case variant), `web_fetch`, `todo`,
`hashline_edit`, and the empty string return false. No production lines
changed.
