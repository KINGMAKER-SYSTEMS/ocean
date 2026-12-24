# A timed-out command keeps its output, and a failed one shows its end

- worktree: fix/keep-timed-out-output
- date: 2026-12-22
- time: 18:04 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-runtime src/tools/bash.rs, src/tools/delete_guard/host.rs, src/repeat_guard.rs
- validation: on macOS with an empty `HOME`: `cargo test --locked -p ocean-runtime`; `cargo test --locked -p ocean-daemon`; `cargo clippy --locked -p ocean-runtime -p ocean-daemon --all-targets -- -D warnings`; `cargo xtask docs-check`. The bash, artifact and minimizer tests of `ocean-runtime` also ran in a Linux container

When a bash command reached its time limit, the agent got only `command timed out after Nms`. The error now has that sentence and then what the command printed. The process group is still killed at once, unless it has pipe filters such as `tail`. Then the other processes are killed first, shells before their children, and the filters get up to 0.5 seconds to print, so `cmd | tail -n 50` gives its last lines. No signal is used that a shell could handle, because the shell would go on with its next command. A timed-out call returns at most about 0.7 seconds later than before. With no output the text is the same as before. Halt still kills at once.

A long text output of a failed or timed-out command now shows its first 3,000 and last 7,000 bytes instead of its first 10,000, because the reason is usually at the end, also when the program was stopped in the middle of a character. Successful commands, binary output and incomplete captures read as before. A refusal of the delete guard still comes first in the error, with the captured output below it, and `/health` still shows no path when the guard's self-test times out. The repeat guard ignores the output of a timed-out command, so the same call that times out again and again still counts as a repeat.
