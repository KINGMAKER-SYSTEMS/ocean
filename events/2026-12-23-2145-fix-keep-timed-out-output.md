# Nothing of a timed-out or halted command keeps running

- worktree: fix/keep-timed-out-output
- date: 2026-12-23
- time: 21:45 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-runtime src/tools/bash.rs
- validation: on macOS with an empty `HOME`: `cargo test --locked -p ocean-runtime`; `cargo test --locked -p ocean-daemon --test delete_guard`; `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`; `cargo xtask docs-check`. The bash tests of `ocean-runtime` also ran in a Linux container

The branch now contains the current main. A stress run of the timeout and the halt found three mistakes in what happens to the processes of a command.

`timeout 30 cmd` and `set -m` put what they run in a process group of its own. Ocean killed only the group of the shell, so such a command went on after the limit and after a halt, and `| tail` lost its output. macOS does not kill a group in one step: of 100 halts of a command that kept starting processes, 62 left some behind. Every command now runs in a Unix session of its own. Ocean finds its processes by that session, in whatever group they are and also when their parent has ended, kills them, and looks again until nothing is left. A program that starts a session of its own is still left alone. A halt takes a few milliseconds longer.

A program with a filter's name that starts a pipeline, such as `tail -f log | grep error`, was given time to print although it never ends, so the output of the real filter was lost. Only a program that reads nothing else than a pipe counts as a filter now.

The session also has no terminal. When the daemon was started in one, a command that asked for a password there waited until its limit. Now it fails at once.

No fault was found in the rest: a command that ends by itself close to its limit, a halt at any moment of a timeout, output that never stops, output that is cut in the middle of a character, 64 timeouts at once, and commands of 400 processes. When a computer has far too little processor time for so many timeouts, a few of them can still lose their last lines, because a filter gets no more than 0.5 seconds to print.
