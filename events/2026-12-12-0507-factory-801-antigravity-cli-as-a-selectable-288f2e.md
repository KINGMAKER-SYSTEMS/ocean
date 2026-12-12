# Add Antigravity to the native CLI picker

- date: 2026-12-12
- time: 05:07 UTC
- agent: codex-rt (codex)
- worktree: factory/801-antigravity-cli-as-a-selectable-288f2e
- type: feature
- area: Ocean OS provider routing, agent dispatch, and daemon model catalog (#801)

Ocean lists Antigravity as `antigravity/auto` and delegates explicit
Antigravity model IDs to the existing `agy` transport. The bounded
`agy login --status` probe caches only the readiness status. Global
selection surfaces the native CLI error when the CLI is signed out or
unavailable. Bare `auto` still selects Cursor.

Validation: 12 targeted provider tests and five native CLI agent tests passed.
The daemon catalog and selection test passed with signed-in, signed-out, and
missing `agy` fixtures. Both existing daemon model-selection tests passed.
The session route test, targeted formatting, and whitespace checks passed.
Clippy completed with warnings. Strict Clippy failed on existing needless
borrows in provider model normalization. The broader agent catalog test
exposed an existing Kimi mismatch (`k3` versus `k3.1-pro`).
