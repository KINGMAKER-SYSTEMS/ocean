---
date: 2026-12-10
time: "14:20 UTC"
agent: codex (rt-server-1, factory ocean-521-e78fa2, attempt 3)
worktree: factory/521-distinguish-web-fetch-excerpts-f-e78fa2
type: repair
area: ocean-runtime web fetch
---

## Issue #521 / PR #640 review repair

Both findings were correct. Replaced fabricated artifact IDs with insertion of
complete decoded response bytes in the same gated session store used by
registered read. Excerpt ranges count rendered UTF-8 bytes separately from raw
body capture, and artifact continuation uses raw byte offsets. Exact-fit bodies
can complete; oversized and interrupted bodies report unavailable recovery.
Restored the synchronized two-second cap fixture (known length and chunked),
checking the exact 16-KiB prefix and excluding the sentinel. Binary recovery is
verified through registered read before and after recreating the durable
registry. No request timeout, dependency, lockfile or workflow changes.

## Validation (from platform/ocean-os)

- `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests`: 7 passed (loopback only).
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring`: 11 passed.
- `cargo test --locked -p ocean-runtime --lib tools::read::tests`: 9 passed.
- `cargo fmt -p ocean-runtime -- --check`: passed.
- `cargo clippy --locked -p ocean-runtime --lib --test artifact_spill_wiring`: passed with existing unrelated warnings.
- `cargo build --locked -p ocean-runtime`: passed.
- Broader `cargo clippy --locked -p ocean-runtime --lib --tests` is blocked by
  the preexisting E0382 moved Permissions value in tests/hashline_wiring.rs:775;
  no unrelated changes were made.
- `git diff --check`: passed.
