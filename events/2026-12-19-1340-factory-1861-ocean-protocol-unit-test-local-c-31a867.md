# llama.cpp props request shape tests (#1861)

- worktree: factory/1861-ocean-protocol-unit-test-local-c-31a867
- date: 2026-12-19
- time: 13:40 UTC
- agent: codex (codex)
- type: test
- area: platform/ocean-os/crates/ocean-protocol

Added direct build-only coverage for the llama.cpp props request method, path,
model encoding, autoload guard, and preservation of existing query parameters.

Validation: `cargo test -p ocean-protocol local_context::` passed.
