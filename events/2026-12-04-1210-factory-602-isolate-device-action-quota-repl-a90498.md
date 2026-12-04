# Device-action quota replay isolation
- date: 2026-12-04
- time: 12:10 UTC
- worktree: factory/602-isolate-device-action-quota-repl-a90498
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: security repair
- area: ocean-daemon device actions (#602)
- change: bounded per-requester/exact-grant quota snapshots; payload-skipping legacy import; durable pending fences retained through failed/interrupted settlement; append-only audit unchanged.
- validation: cargo check -p ocean-daemon and git diff --check pass. Requested device_actions test build is blocked by existing room_tools.rs:1254/1255 Option mismatches and :1392 missing move; temporarily correcting only those test-build errors yields 25 passing device_actions tests, then corrections are restored. cargo fmt --all -- --check reports pre-existing formatting in ocean-hashline, ocean-oauth and ocean-tui; changed Rust source passes rustfmt check.
- review: independent security review requested; exact-head approval remains required before merge. No deployment, live devices, SSH, credential or authority changes.
