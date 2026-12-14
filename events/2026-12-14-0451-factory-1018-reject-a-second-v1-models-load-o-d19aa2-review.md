time: 2026-12-14 04:51 UTC
date: 2026-12-14
agent: ocean-codex
worktree: factory/1018-reject-a-second-v1-models-load-o-d19aa2
type: fix
area: Ocean OS daemon model preload admission

Address the duplicated #1018 review finding: key preload slots by the parsed
`/api/generate` URL so reqwest-equivalent endpoint spellings share admission.
Cover HTTP/HTTPS default ports, release/reclaim, and a held mesh preload rejecting
a local route with an equivalent dot-segment URL. Update the slot-settling test
helper and nearest owning daemon contract; no child index targets changed.

Validation (from platform/ocean-os):
- `cargo test --locked -p ocean-daemon model_load`: passed, 16 tests.
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps -- -D warnings`:
  blocked by 22 existing errors in untouched daemon files; no model_load diagnostics.
- `git diff --check`: passed.
