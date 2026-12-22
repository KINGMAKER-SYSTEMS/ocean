# Native command-line providers get their own 10-minute quiet limit

- worktree: fix/native-quiet-limit
- date: 2026-12-22
- time: 09:33 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os ocean-runtime agent loop
- validation: `cargo test --locked -p ocean-runtime --lib agent_loop` (54 passed); `cargo test --locked -p ocean-runtime` (608 passed); `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`; `cargo fmt --check -p ocean-runtime`; `cargo xtask docs-check`

Antigravity, Grok and Cursor turns run through a command-line program, and they shared the 120-second stall limit meant for HTTP streams. An HTTP stream sends keep-alive bytes while a model thinks, but a command-line program can print nothing for a whole model request, so working turns were stopped as stalled. These turns now wait 600 seconds. A longer `OCEAN_PROVIDER_STALL_SECS` raises that and a shorter one does not lower it. HTTP providers keep 120 seconds. Any output line still resets the timer, an open command still suspends it, and the two-hour ceiling still applies. A program that is really hung now holds its turn for 10 minutes instead of 2; cancelling it still works at once.
