# A pipeline no longer hides that one of its stages failed

- worktree: fix/keep-timed-out-output
- date: 2026-12-24
- time: 00:17 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-runtime src/tools/bash.rs
- validation: on macOS with an empty `HOME`: `cargo test --locked -p ocean-runtime`; `cargo test --locked -p ocean-daemon --test delete_guard`; `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-daemon --test delete_guard -- -D warnings`; `cargo xtask docs-check`. The bash tests of `ocean-runtime` also ran with bash 3.2 and in Linux containers

`cargo test 2>&1 | tail -40` ended with `[exit 0]` whatever cargo did, because the exit code of a pipeline is that of its last stage. When an earlier stage failed, the result now ends with `[exit 0; pipeline stages exited 101 0]`. It stays a success: Ocean says what happened, and the model decides. A long output then shows its first 3,000 and last 7,000 bytes, as after a failure. So does the output of a command that left something running, whose end says how that is doing. `yes | head` is no failure, although `yes` ends with 141, because `head` had read enough.

For a command with a `|`, the shell starts with an `EXIT` trap that writes bash's `PIPESTATUS` to a temporary file. `pipefail` would have been simpler, but it makes `| head` fail and skips the rest of `a | b && c`. The trap changes nothing else about the command: not its exit code under `set -e`, not its line numbers, and not a trap that the login files or the command itself set. It costs a few milliseconds. One thing differs when the command is a single program with a `|` in an argument, and a signal kills that program: the shell now says so and returns 137, where the result used to be `[exit -1]`.

Ocean sees only a pipeline that is the last command, and none in parentheses or in a function. A command with its own `EXIT` trap, or one that ends in `exec`, gets `[exit N]` as before. So does every command on Windows. A syntax error in the first line, and `ps`, show the short text that Ocean puts in front of such a command.
