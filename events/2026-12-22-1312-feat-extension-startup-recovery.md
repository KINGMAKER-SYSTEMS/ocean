# The daemon finishes or undoes an interrupted extension change when it starts

- worktree: feat/extension-startup-recovery
- date: 2026-12-22
- time: 13:12 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-daemon extension registry
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo test --locked -p ocean-daemon`, including two tests that start the real daemon on a temporary config folder; `cargo clippy --locked -p ocean-daemon --all-targets -- -D warnings`; `cargo check --locked -p ocean-daemon --features registry-portability-check`; `cargo xtask docs-check`

The registry writer could already recover from its journal, but nothing called it at startup. The daemon now runs that recovery before it creates the extension supervisor or serves a route. A change interrupted before its commit point is undone and one interrupted after it is finished. If recovery fails, the daemon logs one fixed code and starts anyway, and a half-changed registry stays unreadable.

A config folder without extensions is left alone: recovery returns before it creates its lock file. The leftover folder of an interrupted first install is removed; a plain file or a link with such a name is kept. No route or command changes the registry yet, so ordinary installations see no difference. Ported from the earlier repository's extension work, with the check for an empty config folder added.
