# Pending canonical ledger receipt

Canonical append deferred: this factory run permits changes only inside this
working copy and prohibits a worktree-local `events.md`.

- date: 2026-12-02
- time: 04:41
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: ocean-daemon legacy prompt request lifecycle (#248)
- worktree: factory/248-legacy-v1-prompt-and-v1-requests-028622
- change: Arm a registry-only drop guard immediately after registering both legacy
  prompt routes. Move the armed guard into async request tasks before spawning,
  disarm after result recording, and terminalize orphaned requests using the
  existing cancellation-aware finalizer without fabricating agent-turn events.
  Add panic, handler-drop, abort-before-first-poll, cancellation, completion,
  disarm and handler-wiring regressions; update the owning crate contract.
- validation (from platform/ocean-os):
  - `cargo test --locked -p ocean-daemon legacy_prompt_terminal -- --test-threads=1`: 4 passed.
  - `cargo test --locked -p ocean-daemon terminal_guard -- --test-threads=1`: 7 passed.
  - `cargo test --locked -p ocean-daemon request_ -- --test-threads=1`: 29 passed.
  - `git diff --check`: passed.
- existing unrelated failure: `cargo test --locked -p ocean-daemon
  longhouse_turn_preparation_call_sites_and_order_are_exact -- --test-threads=1`
  fails because its source assertion expects `state.runtime.resolve_cwd_for_turn(`
  in the agent-turn handler. Reproduced identically using unchanged HEAD main.rs;
  restored the issue fix afterward and reran all three passing test filters above.
- review: read-only subagent follow-up found no remaining actionable defects
  introduced by the diff. The scheduler-race concern was fixed with
  an explicit cleanup-completion wait, and orphan diagnostics clarified. The
  existing permission-waiter teardown gap also affects agent-turn orphan cleanup
  and is outside this registry-only issue's scope.
