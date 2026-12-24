# Review fixes for the end of a bash command

- worktree: fix/keep-timed-out-output
- date: 2026-12-24
- time: 17:19 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-runtime src/tools/bash.rs
- validation: `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`, `cargo test --locked -p ocean-runtime` and `cargo test --locked -p ocean-daemon --test delete_guard` on macOS and Linux; the bash tests of `ocean-runtime` also with bash 3.2 and 5.1; `cargo xtask docs-check`. The new rules for old bash versions, processes and time were taken out one at a time, and a test failed each time

Two reviews of this branch found mistakes, which are corrected.

The entry of 00:17 says that the `EXIT` trap for a pipeline changes nothing else about the command. That was wrong for bash before 5.2, which includes the bash 3.2 of macOS. When the shell itself fails there, for example for an unset variable in a `set -euo pipefail` script, a trap can turn its exit code into 0, and the script went on. Such a bash now gets no trap, and its result ends with `[exit N]` as before this branch. With `set -v`, bash also prints the trap.

An error for a time limit now ends with `[timed out after Nms]` when the command had printed something, because the terminal client shows only the last lines of a long result. Its output is also complete when a server with a session of its own still has it open. Before, only the first 10,000 bytes were shown, without a link to the rest.

When there is no log for a background process, for example because the disk is full, the process is stopped as before, but the output and the exit code of the command are no longer lost. A background process that ended within its second is no longer reported as running when the computer was too busy to notice in time.

GNU awk opens another input when its pipe has ended, so at the limit it could be killed in its `END` block before it printed. A program that was a pipe filter once now stays one. `exit` in a command hides the stages of a pipeline when there is a `~/.bash_logout`, because bash runs that file first; the result then ends with `[exit N]`.

macOS does not answer the usual question about a set-user-id program such as `top`, so one with a process group of its own went on after a limit or a halt. Ocean now asks for the short record, which needs libc 0.2.189.
