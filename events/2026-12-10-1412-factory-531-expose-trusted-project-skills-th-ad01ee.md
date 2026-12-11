---
date: 2026-12-10
time: 14:12 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
type: feature
area: ocean-agent / ocean-longhouse / ocean-daemon
worktree: factory/531-expose-trusted-project-skills-th-ad01ee
---

## Issue #531 — trusted project skill index

- Reuse the operator-owned canonical checkout/grant resolver for Codex
  `.agents/skills`, OpenCode `.opencode/skills`, and Claude `.claude/skills`.
  OpenCode is an explicit named compatibility source, not a settings importer.
- Import only immediate `SKILL.md` files using existing confined no-follow
  regular-file handles. Bound enumeration to 256 entries per source and each
  UTF-8 Markdown file to 64 KiB; refuse partial overflowing listings, links,
  control bytes, and truncation. Never load scripts, support files, or home settings.
- Document exact case-sensitive frontmatter-name identity. Native definitions
  take precedence; ambiguous project names are denied. Strict YAML metadata
  errors and ambiguity return origin-bearing fixed diagnostics without contents
  or raw parser errors. Fetch of rejected identities returns conflict.
- Share resolver snapshots across turn advisory, prepare/inspect, and skills
  query/fetch. Cache only the existing native/home scan; merge project snapshots
  freshly and fetch captured Markdown without reopening cached paths.
- Add provider-free fixtures for all three sources, grant filtering, nested
  checkout boundaries, ranking/fetch, duplicate errors, malformed metadata,
  native precedence, revocation, size/enumeration limits, and symlink retargets.
- Repair two pre-existing test-only compilation errors in `room_tools.rs`
  required to compile the requested daemon binary tests: optional sequence
  arguments and an owned mock-server closure. No Room production behavior changed.

## Validation

Passed from `platform/ocean-os` with workspace-local Cargo home/target/temp:

- `cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_skill`
  — 6 passed; no provider calls.
- `cargo test --locked -p ocean-longhouse --lib prepare::tests`
  — 38 passed, 1 ignored.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon longhouse_preparation_`
  — 3 passed (HTTP envelopes/extractors and read-only source boundary).
- `cargo clippy --locked -p ocean-agent -p ocean-longhouse -p ocean-daemon --no-deps`
  — passed with existing warnings.
- Changed-file rustfmt checks and `git diff --check`.

Additional regression probes revealed unrelated existing failures, left out of
this bounded feature repair:

- `cargo test --locked -p ocean-daemon --bin ocean-daemon longhouse_turn_preparation_`
  — 2 passed, including the updated blocking/fail-open source guard; the old
  call-sites/order source assertion still searches for `register_running_request(`
  in a legacy handler that now calls `register_running_request_with_registration(`.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon room_tools::tests:: -- --test-threads=1`
  — 2 passed, 5 failed: four fixtures refuse admission with `room_owner_required`,
  and the existing URL-policy assertion expects IPv6 ULA refusal.

No workflow, dependency, lockfile, provider, deployment, or external-system change.
