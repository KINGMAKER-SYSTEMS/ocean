# Project skill snapshot composition (#721)

- date: 2026-12-11
- time: 08:35 UTC
- worktree: factory/721-compose-project-skill-snapshots-b07bfb
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: implementation
- area: ocean-longhouse snapshot index
- Added typed snapshots, bounded strict YAML metadata and fixed origin diagnostics;
  exact names retain Ocean/repo precedence and reject ambiguous project entries.
- Fresh projects compose over native TTL metadata and recompute generic terms;
  daemon changes only adapt existing snapshot consumers, without new integration.
- Validation: prepare::tests (50 passed, 1 host-dependent ignored), daemon test-target
  cargo check, scoped rustfmt, cargo xtask docs-check and git diff --check passed.
