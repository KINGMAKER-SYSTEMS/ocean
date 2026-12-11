# Expose trusted project skills (#531)

- date: 2026-12-11
- time: 07:49 UTC
- worktree: factory/531-expose-trusted-project-skills-th-aabb14
- agent: codex-rt (codex)
- type: feature
- area: ocean-agent project compatibility, ocean-longhouse skill index, ocean-daemon preparation and librarian

Resolve the operator's project grants for Codex, OpenCode and Claude.
Discover only confined bounded SKILL.md manifests and give native definitions
precedence over imported names. Exclude ambiguous or malformed imports with
origin diagnostics. Turn preparation, query and fetch share the current
snapshot; no imported body survives grant revocation in the cache.

Validation from platform/ocean-os (offline, no provider calls):

- `cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_skill`: 1 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon longhouse_turn_preparation_source_preserves_blocking_fail_open_boundary`: 1 passed.
- `cargo fmt -p ocean-agent -p ocean-longhouse -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-agent -p ocean-longhouse -p ocean-daemon --no-deps`: passed with existing warnings.
- `git diff --check`: passed.
