# Log the gate status line while a turn waits in a local model's line

- worktree: factory/2388-follow-up-for-pr-2303-the-refere-584946
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feat
- area: ocean-os ocean-protocol openai gate (#2388)
- validation: `cargo test --locked -p ocean-protocol --lib a_wait_logs_the_gate_status`; `cargo fmt -p ocean-protocol --check`.

A turn waiting for a host-wide model slot now logs its queue's gate status line (the `gate_status` line) when the wait starts and once a minute after, through `acquire_host_key` in `providers/openai.rs`.
