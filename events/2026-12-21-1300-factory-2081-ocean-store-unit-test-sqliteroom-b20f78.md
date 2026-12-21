# Unit-test settle_room_agent_run_answer_from_evidence; deflake codex mock script

- worktree: factory/2081-ocean-store-unit-test-sqliteroom-b20f78
- date: 2026-12-21
- time: 13:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-store tests, ocean-daemon voice_realtime_codex_tests (#2081)
- validation: `cargo test -p ocean-store --test answer_settle_from_evidence`; `cargo test -p ocean-daemon --bin ocean-daemon voice_realtime_codex`.

Adds tests/answer_settle_from_evidence.rs. CI failed on a flaky ETXTBSY ("Text file busy") when the daemon test spawned a freshly written mock script; the helper now probes exec until the script is no longer busy.
