# Restore project skill query wire compatibility (#748)

- date: 2026-12-12
- time: 20:19 UTC
- worktree: factory/748-preserve-project-skill-query-wir-67ef10
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os

Restored the `project_open_code` JSON tag for project skill briefs and
projected structured index diagnostics to strings for the v1 skill query.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::project_compat_skill_query_fetch_and_denials -- --exact`
  failed before the fix on the source tag and diagnostic shape, then passed
  after the fix. The isolated fixture checks query, fetch, and prepared turns.
- Targeted rustfmt and `git diff --check` passed.
- `cargo clippy --locked -p ocean-daemon -p ocean-longhouse` passed with warnings.
