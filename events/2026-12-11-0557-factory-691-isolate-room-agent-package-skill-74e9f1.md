# Isolate Room agent package skill-layer fixtures (#691)

- date: 2026-12-11
- time: 05:57 UTC
- worktree: factory/691-isolate-room-agent-package-skill-74e9f1
- agent: codex-rt (codex)
- type: fix
- area: ocean-daemon Room agent authority tests

Capture each package from the temporary agents root and resolve the captured
snapshot directly, without installed packages or environment mutation. Preserve
skill selection, order, prompt composition, digest invalidation, size and UTF-8
assertions; also compare the resolved digest to the captured package digest.

## Validation

From `platform/ocean-os`, on Ubuntu 26.10 (rt-server-2), Rust 1.97.0,
using cached locked dependencies after the initial registry fetch stalled:

- `cargo test --locked -p ocean-daemon room_agent_authority::tests::skills_layer_loads_per_agent_from_the_digest_snapshot_and_composes`: passed (1 test).
- `cargo test --locked -p ocean-daemon room_agent_authority::tests::skills_layer_refuses_oversized_and_non_utf8_skills`: passed (1 test).
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --tests`: passed (existing warnings).

When workflow changes are authorized, remove these exact two test names from
the #682 CI skip list. No workflow modification in this branch.
