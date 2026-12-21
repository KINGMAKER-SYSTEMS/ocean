# Unit-test TermPane::send_key and pump against /bin/sh

- worktree: factory/2149-ocean-tui-shell-pty-rs-unit-test-c43abf
- date: 2026-12-20
- time: 17:00 EST
- agent: ocean-claude
- type: test
- area: ocean-tui shell/pty.rs (#2149)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-tui shell::pty` (see summary).

Added a `#[cfg(all(test, unix))]` module `pty_io_tests` in `pty.rs`: types `echo ocean_pty_ok` + Enter through `send_key`, pumps until the vt100 screen shows the output, checks pump reports true then false once drained, and checks an unmapped key (F1) sends nothing.
