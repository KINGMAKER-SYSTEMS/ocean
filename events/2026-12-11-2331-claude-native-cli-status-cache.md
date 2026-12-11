# Reuse native CLI readiness probes for 60 s

- date: 2026-12-11
- time: 23:31 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/native-cli-status-cache
- type: fix
- area: platform/ocean-os ocean-providers native_cli

One tailnet daemon answered `/v1/models` in 6-13 s while an isolated daemon
of the same build on the same machine answered in 3 ms from cache. The
difference was Grok readiness: every catalog request ran `grok models` at
least three times (static catalog readiness, picker route readiness and the
native status block), and there that command takes about 3 s. The model
picker, including mesh routes, waited on it every time it opened.

A probe's result is now reused for 60 s per provider, executable and HOME.
An API-key route still answers without probing; a stale entry is probed
again and replaced.

Validation: `cargo test -p ocean-providers` including
`a_probe_is_reused_while_fresh`; `cargo clippy -p ocean-providers --all-targets -- -D warnings`;
live `/v1/models` latency on the affected daemon before and after.
