# A paused command is not a finished one

- worktree: fix/keep-timed-out-output
- date: 2026-12-24
- time: 18:58 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-runtime src/tools/bash.rs
- validation: `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings` and `cargo test --locked -p ocean-runtime` on macOS and Linux; `cargo test --locked -p ocean-daemon --test delete_guard` on Linux; `cargo xtask docs-check`. The new test failed on macOS without the fix

When somebody paused a running command on macOS for a moment, for example to free the computer, this branch took it for finished. One second later the call returned with `[exit -1]` and a note about a background process, and the command was killed. The cause is that macOS also answers for a paused process when it is asked for one that has ended. Ocean now looks at the kind of answer. A paused command goes on when it is continued, and otherwise ends at its time limit with the output so far. Linux was right already.
