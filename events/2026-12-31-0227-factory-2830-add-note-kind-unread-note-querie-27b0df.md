---
time:      [02:27] [12-31-26]
date:      2026-12-31
agent:     qwen4 (codex)
worktree:  factory/2830-add-note-kind-unread-note-querie-27b0df
type:      [fix]
area:      [platform/ocean-os/crates/ocean-store] lib.rs back under its size limit
---

CI's Rules job failed docs-check: `crates/ocean-store/src/lib.rs has 22628 lines and may have 22627`. The note work added one line to the crate-root re-export of `session_messages`, pushing that file over its number in `docs/file-size-limits.txt`. Instead, `session_messages` is now a `pub mod`, like `places`, `snapshot` and `storage`, so `NOTE_DAYS` stays exposed as `ocean_store::session_messages::NOTE_DAYS` and the root re-export block returns to its main-branch shape. The module's helpers stay `pub(super)`, so nothing else becomes reachable. No other code changes.

Validation: `cargo xtask docs-check --main HEAD^1` (PASS), `cargo test --locked -p ocean-store --lib session_messages` (29 passed), `cargo fmt -p ocean-store -- --check`, `cargo clippy --locked -p ocean-store`, `cargo check --locked -p ocean-daemon`.
