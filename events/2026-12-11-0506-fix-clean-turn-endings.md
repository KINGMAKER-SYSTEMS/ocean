# Clean turn endings: round limit, Codex shell placeholders, shutdown, Esc

- date: 2026-12-11
- time: 05:06 UTC
- worktree: fix/clean-turn-endings
- agent: claude-code (claude-opus-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-runtime, ocean-daemon, ocean-tui

Four defects reported from live use, each reproduced (on the Linux box's
legacy build) and confirmed still present on canonical main before porting.

1. Round-limit replies pasted raw tool output into the chat. The reserved
   synthesis round hid the tool schemas, but a tool call the model made anyway
   was still executed, so the turn ended on a tool result and
   `tool_limit_fallback_reply` echoed up to 2000 bytes of it after "I reached
   the step limit". A synthesis-round tool call is now never executed: it is
   answered with an error result (transcript stays valid) and the model gets
   one more tools-off round to summarize. If that also fails, the reply is one
   plain line with no tool output.
2. Codex models could not use the shell tool in argv mode. They fill every
   schema property, sending `"command": ""` beside a real `argv`, which was
   refused as "provide exactly one of 'command' or 'argv', not both". An empty
   `command` or empty `argv` now counts as absent.
3. Shutdown could wait unbounded on open connections before the turn drain ever
   ran (observed: 90s stop-sigterm then SIGKILL on systemd). Canonical already
   ends the screencast stream on shutdown, which was the observed trigger; the
   unbounded wait itself remained. Connections now get
   `OCEAN_SHUTDOWN_CONNECTION_GRACE_SECS` (default 5s), and turns still running
   when the 20s drain grace ends are cancelled through their own cancel token
   and given 5s to unwind instead of being abandoned at exit.
4. Esc did not stop a turn when keyboard focus was on a side rail, and a click
   on a rail moved keyboard focus there (Enter then did nothing). Rail clicks no
   longer take keyboard focus, and Esc from a rail returns to chat and also
   interrupts a running turn.

Interrupt via `POST /v1/requests/{id}/cancel` was already clean (tool child
killed, valid transcript, next turn runs); unchanged.

## Validation

Run from `platform/ocean-os`, all `--locked`, at `-j2`:

- `cargo test -p ocean-runtime --test agent_loop_e2e`: 33 passed, including
  the two new synthesis-round tests and the updated Kimi and
  deferred-diagnostics cases.
- `cargo test -p ocean-runtime --test m2b_command_minimization`: passed,
  including the new empty-placeholder cases.
- `cargo test -p ocean-runtime --lib tool_limit`: passed.
- `cargo test -p ocean-daemon --bin ocean-daemon -- drain_
  bounded_after_shutdown`: 5 passed; `-- shutdown supervised`: 9 passed.
- `cargo test -p ocean-tui -- esc interrupt clicking_a_side_rail focus`:
  25 passed, including the three new focus/Esc tests.
- `rustfmt --check` on every changed file: clean.
- `cargo clippy --no-deps -p ocean-runtime -p ocean-daemon -p ocean-tui
  --all-targets -- -D warnings`: no findings in changed code; the 13 it
  reports are pre-existing on main in untouched files.
- Not run: release builds (operator hold on this host's load); CI is the build
  proof.
