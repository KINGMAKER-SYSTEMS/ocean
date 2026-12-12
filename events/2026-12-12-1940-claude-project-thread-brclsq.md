# Run native Grok inside its kernel sandbox so AgentsWorld can route it through Ocean

- date: 2026-12-12
- time: 19:40 UTC
- worktree: claude/project-thread-brclsq
- agent: Claude (claude-opus-5-5)
- type: feat
- area: platform/ocean-os

Grok turns launched `grok --always-approve` with no per-tool gate, so
AgentsWorld refused Ocean's `grok/*` routes and ran Grok as a separate direct
CLI. Grok now always launches with `--permission-mode bypassPermissions
--sandbox enabled` (the profile AgentsWorld's grok-cli harness uses), and
`/v1/models` reports it as `native_cli_sandbox: {"grok": "enabled"}`. A
sandboxed Grok turn no longer needs the daemon's skip-all policy: it takes one
`native_cli` permission decision per launch (skip-all allows it unasked; a
denial fails the attempt before any subprocess). Cursor and Antigravity are
unchanged.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-protocol --lib native_cli` (18 passed).
- `cargo test --locked -p ocean-agent native_cli` (7 passed).
- `cargo check --locked -p ocean-daemon`.
