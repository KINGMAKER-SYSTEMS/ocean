# One start for commands, which also ends them with the daemon

- worktree: feat/live-output
- date: 2026-12-24
- time: 23:46 UTC
- agent: Claude Opus 5.6
- type: merge
- area: ocean-os ocean-spawn, ocean-runtime, ocean-daemon
- validation: all tests (4,723) of `ocean-spawn`, `ocean-runtime`, `ocean-agent`, `ocean-daemon`, `ocean-acp`, `ocean-tui` and `ocean-agent-sdk` and those of `ocean-surface-ui` on Linux, the tests of `ocean-spawn` and of the bash tool on macOS, and `cargo xtask docs-check`. Clippy reports nothing in the changed code; 15 reports in `ocean-agent`, `ocean-tui` and `ocean-daemon` are in code that main has too. Each of the three rules was taken out once, and its test failed

Main had meanwhile added three rules to the code that this branch moved out of `bash.rs`: a daemon that ends early kills the commands that its turns wait for, a start that hung runs nothing for a daemon that has ended, and the call of a killed command never returns. They now live in `ocean-spawn`. `Group::start` replaces `Group::new` and the separate start of each caller: it makes the session, puts the command on the list for `kill_running_commands`, and refuses once the process is ending. So there is no way left to hold a command that the list does not have.

The agent loop calls `execute_reporting` here and not `execute`, so the wait of a killed command is there, and the test from main now calls that too. It fails when the wait is only in `execute`, and when a start is not on the list. The test with a start that hangs moved to `ocean-spawn`.

The private browser from main starts Chrome by itself, so its file is on the list of those that do.
