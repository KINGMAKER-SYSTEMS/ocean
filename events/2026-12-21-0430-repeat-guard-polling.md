# Repeat guard: let slow polls run, and cap the forced summary

- worktree: fix/stop-repeat-loops
- date: 2026-12-21
- time: 04:30 EST
- agent: claude (Opus 5.5)
- type: fix
- area: ocean-runtime repeat_guard + agent_loop
- validation: `cargo test --locked -p ocean-runtime --lib repeat_guard`; `cargo test --locked -p ocean-runtime --test agent_loop_e2e`; full ocean-runtime suite; fmt; clippy lib and agent_loop_e2e; both new e2e tests shown failing with their fix disabled.

Two fixes from review. A round whose tools take 10 seconds or more (a build or subagent status check after a wait) now counts as waiting, not looping, so polling a long job no longer ends the turn early. And once the guard trips, a model that keeps calling tools gets the same short budget as at the step limit (the summary round plus one more) instead of running on to the 200-round limit.
