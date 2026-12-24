# A server in the background no longer keeps a command waiting

- worktree: fix/keep-timed-out-output
- date: 2026-12-23
- time: 23:28 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-runtime src/tools/bash.rs
- validation: on macOS with an empty `HOME`: `cargo test --locked -p ocean-runtime`; `cargo test --locked -p ocean-daemon --test delete_guard`; `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-daemon --test delete_guard -- -D warnings`; `cargo xtask docs-check`. The bash tests of `ocean-runtime` also ran in a Linux container

`cd DIR && nohup server > log 2>&1 &` keeps the output of the command open, because the subshell around the server has it too. Ocean read the output to its end, so the call hung until its time limit, and then the server was killed. In one week that happened to 28 of 131 commands with a background process.

A command now ends with its shell. What still has its output open one second later is a background process. The call then returns the output so far, with the exit code of the shell and a note that names the process groups to stop and a private log in the temporary folder. Ocean goes on reading the output into that log. A server that cannot start still shows its error in the result, because it ends within that second. A halt stops everything until the call has returned.

The log starts over after 8 MiB, because its end says more than its beginning. The delete guard still checks what such a process does. The repeat guard ignores the process group and the log's name, which are new in every result, so it still notices a model that starts the same server again and again.

Two limits remain. After a restart of the daemon nobody reads that output any more, so a process that prints there gets an error; one that prints to a file of its own does not. On Windows the call still waits for the output to end.
