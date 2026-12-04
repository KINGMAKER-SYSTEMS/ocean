time: 2026-12-04 13:17 America/New_York
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/612-draft-rooms-phase-3-remote-resou-711a20
base: d2ae0b37
type: proposed design
area: Ocean OS / Rooms documentation

Added the Proposed — awaiting operator acceptance Phase 3 remote-resource
manifest for #612. It specifies node enrollment and authenticated transport,
owner-local storage/credentials, signed advertisements and room:// resolution,
two-generation admission/revocation, bounded stat/list/read/GitHub reads, replay/audit,
redacted Surface state, threats, staged ownership, migration, gates and rollback.
The compact operator-rulings checklist recommends defaults without claiming
acceptance. #500's github_read is proposed as a scoped grant plus repository
operation; factory_status and factory_request remain separate deferred work.
Existing grant-only outbound tools are distinguished from Phase 3 authority.
Independent review corrections retain the ratified opaque resource URI and
node-local binding authority, include stat, and pin TLS certificate trust and
rotation before the later cryptographic implementation review gate.

Linked the proposal from the Rooms roadmap and docs spec index; updated the
owning docs devlog. No runtime, capability set, configuration, feature gate,
credential, workflow, live resource or deployment changed. Acceptance and later
implementation PRs remain required before any new remote call is enabled.

Validation:
- `cd platform/ocean-os && cargo xtask docs-check` passed (32 packages,
  176 active Markdown files, 237 local links). Existing unused workspace
  dependency warnings only.
- `git diff --check` passed.
- `cd platform/ocean-os && cargo test -p xtask docs_check` passed: 6 tests.
- Repository-local links in changed/new Markdown passed (70 targets), including
  the new root event file. CI scope selects Ocean because component ROADMAP.md
  is a build input; Surface is skipped. Workflows are unchanged.
- No heading-fragment links introduced; no runtime behavior or dependency change
  requiring crate tests, formatting or lockfile updates.
