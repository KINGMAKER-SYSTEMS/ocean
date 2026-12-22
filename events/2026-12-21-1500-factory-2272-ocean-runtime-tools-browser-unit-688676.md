# Unit-test browser_tools stub suite

- worktree: factory/2272-ocean-runtime-tools-browser-unit-688676
- date: 2026-12-21
- time: 15:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-runtime tests (#2272)
- validation: `cargo test -p ocean-runtime --test browser_tools_stub`; rustfmt check on the new file.

Adds tests/browser_tools_stub.rs covering the 19-tool count, unique `browser_` names, object schemas, and the `browser_host_unavailable` result on navigate in the default (no legacy-chromium) build. No src changes.
