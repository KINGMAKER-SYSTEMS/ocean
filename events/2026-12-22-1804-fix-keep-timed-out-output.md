# A timed-out command keeps its output, and a failed one shows its end

- worktree: fix/keep-timed-out-output
- date: 2026-12-22
- time: 18:04 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-runtime src/tools/bash.rs, src/tools/delete_guard/host.rs
- validation: on macOS with an empty `HOME`: `cargo test --locked -p ocean-runtime`; `cargo test --locked -p ocean-daemon` (one voice test with a 500 ms limit failed in the full run and passed three times alone); `cargo clippy --locked -p ocean-runtime -p ocean-daemon --all-targets -- -D warnings`; `cargo xtask docs-check`

When a bash command reached its time limit, the agent got only `command timed out after Nms`. The error now has that sentence and then what the command printed. The command is asked to stop before it is killed, shells before their children, and pipe filters such as `tail` are left to finish, so `cmd | tail -n 50` gives its last lines. Everything left in the process group is killed, at the latest after 0.7 seconds, and a timed-out call returns at most about 0.9 seconds later than before. With no output the text is the same as before. Halt still kills at once.

A long text output of a failed or timed-out command now shows its first 3,000 and last 7,000 bytes instead of its first 10,000, because the reason is usually at the end. Successful commands, binary output and incomplete captures read as before. A refusal of the delete guard still comes first in the error, with the captured output below it, and `/health` still shows no path when the guard's self-test times out.
