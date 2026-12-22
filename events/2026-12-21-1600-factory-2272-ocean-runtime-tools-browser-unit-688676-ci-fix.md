# Deflake ocean-tui unmapped-key pty test

- worktree: factory/2272-ocean-runtime-tools-browser-unit-688676
- date: 2026-12-21
- time: 16:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-tui shell/pty.rs tests (#2272 CI)
- validation: `cargo test -p ocean-tui --bin ocean-tui pty_io_tests` run 3 times, 2 passed each.

CI failed on `unmapped_key_sends_nothing_and_does_not_panic`, unrelated to the browser stub tests. The test stopped waiting after one quiet poll, so late shell startup output was counted as output from the F1 key. It now requires 5 consecutive quiet polls before the keypress.
