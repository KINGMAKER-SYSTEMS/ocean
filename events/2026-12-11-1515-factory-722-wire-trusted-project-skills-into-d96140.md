# #722 — Trusted project skills in daemon preparation and fetch
- date: 2026-12-11; time: 15:15 UTC
- agent: codex-rt (codex); host: rt-server-1
- worktree: factory/722-wire-trusted-project-skills-into-d96140
- type: fix; area: platform/ocean-os/crates/ocean-daemon
Fresh confined snapshots now serve shared preparation/query/fetch; rejected origins return 409. Eight reference fixtures ported without prerequisite changes; #54 current-head independent approval remains held.
Validation: locked daemon filters project_compat_skill (9), longhouse_preparation_ (3), longhouse_turn_preparation_ (3), and individual query cap, query-to-fetch and cwd workflow tests (1 each) passed; scoped rustfmt, cargo xtask docs-check and git diff --check passed.
