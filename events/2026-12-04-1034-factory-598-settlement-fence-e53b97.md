# Preserve device-action completion cooldown on persistence failure (#598)

date: 2026-12-04
time: 10:34 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/598-bound-device-action-audit-payloa-e53b97
type: fix
area: ocean-daemon/device_actions

Both PR #600 review findings are correct. Persist a per-requester/grant pending
fence before cooldown-enabled dispatch and clear it only after the completion
timestamp is synced.
A failed settlement update cannot release admission using the old reservation
timestamp, including after reopening state. Unfinished dispatches remain fenced
until recovery establishes durable completion; they are never redispatched.
The owning daemon devlog now describes v2 audit versus quota ownership, binary
timestamps, legacy replay, and fail-closed recovery. No child index changed.

Validation:
- `cargo test --locked -p ocean-daemon --bin ocean-daemon device_actions:: -- --test-threads=1`:
  32 passed with temporary test-compilation corrections in unrelated
  `room_tools.rs` (RunTracker arguments wrapped in Some; handler closure move).
  These corrections were restored afterward and are not part of this change.
  The unmodified test target is blocked by existing E0308/E0373 errors there.
  Tests use the actual daemon module, not an extracted source harness.
- New regressions cover unchanged old timestamp after settlement-write failure,
  durable restart fencing, unrelated-key admission, file/directory sync failures,
  and durable completion recovery. Uncooldowned and daily-cap-only read actions
  retain their existing overlap/admission behavior. Existing live overlap test verifies clearing
  the fence on successful settlement.
- `cargo check --locked -p ocean-daemon`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps`: passed
  with existing warnings.
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/device_actions.rs`
  (from platform/ocean-os): passed. `cargo fmt --all -- --check` remains blocked
  by pre-existing hashline/OAuth/TUI formatting; unrelated files were preserved.
- `git diff --check`: passed. Compiler wrapper disabled (`RUSTC_WRAPPER=`)
  because sccache's socket path exceeds SUN_LEN under the supplied scratch path.

Independent working-diff review identified overly broad fencing of actions
without cooldowns; the fence is now scoped to cooldown-enabled actions and the
new uncooldowned-action regression passed.

Follow-up review identified known pre-dispatch exits that could strand a fence.
Failed marker durability and final authority refusal now clear the fence without
refunding quota; the new pre-dispatch fault regression passed.
