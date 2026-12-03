# Surface council explicit roster

- worktree: factory/545-backend-longhouse-council-defaul-b9081d
- date: 2026-12-03
- time: 10:35
- agent: ocean-codex
- type: fix
- area: apps/ocean-surface council

Address PR #551's correct review finding: Surface still submitted only a
question after council admission began requiring explicit models. Load ready
legacy model ids from the daemon, require operator selection of a nonempty
roster, send that roster, and decode application-level failures even on HTTP 200.
Keep failed question drafts and show errors instead of silently clearing them.
The route catalog is deliberately not used: convene accepts legacy model ids.

Validation: focused council unit tests, Rust formatting, WASM Clippy, and the
real Trunk web build (results recorded in the completion summary). No provider
calls or live councils are used for verification.
