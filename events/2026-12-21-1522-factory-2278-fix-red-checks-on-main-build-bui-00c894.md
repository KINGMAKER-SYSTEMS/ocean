# Retry transient ETXTBSY when spawning the codex realtime binary

- worktree: factory/2278-fix-red-checks-on-main-build-bui-00c894
- date: 2026-12-21
- time: 15:22 EST
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon voice_realtime_codex (#2278)
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon voice_realtime_codex` (7 passed); `cargo fmt -p ocean-daemon --check`.

Build Ocean failed on main because a freshly written mock codex script hit `Text file busy` (ETXTBSY) when another test thread forked while the script's write descriptor was still open. `check_version` and `Client::spawn_with_bin` now spawn through `spawn_retrying_busy`, which retries ETXTBSY for up to about 1s. Adds a Linux test that holds a write handle open to force ETXTBSY and releases it mid-retry.
