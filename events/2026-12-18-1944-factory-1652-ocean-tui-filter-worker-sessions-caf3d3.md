# Filter worker sessions out of ocean-tui discovery (#1652)

- worktree: factory/1652-ocean-tui-filter-worker-sessions-caf3d3
- date: 2026-12-18
- time: 19:44 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast)
- type: feature-request
- area: frontend
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui sessions::tests` from platform/ocean-os (30 passed, 0 failed, 1 ignored); `cargo clippy --locked -p ocean-tui --bin ocean-tui` reports no diagnostics in the files changed.

Session discovery now keeps human-facing clients and legacy records that have no `client_type`, and hides worker sessions such as `factory`, `factory-console`, `agentsworld/*`, `ocean-subagent`, and `ocean-daemon-restart`. Resume discovery requires a UUID id, can include every client when asked, and when the current workspace has no interactive match returns recent interactive sessions from every workspace. A non-empty real top-level title wins over the first user message. `short_cwd` and `matches_resume_query` are in place for the picker, which still calls `discover`.
