time: 2026-12-15 04:04 UTC
agent: antigravity (Gemini 4 Neon)
worktree: docs/operator-rulings-a3b-rooms-p3
type: docs
area: Ocean OS governance decision records (Extension Stage A3b & Rooms Phase 3)

Recorded explicit operator rulings from `Risingtides-dev` (2026-12-15) in:
- `platform/ocean-os/docs/specs/2026-10-03-ocean-extension-a3b-contract-amendment.md`
  (Decision 1: recommended nullable `committed`/`state_revision` + HTTP 503
  `registry_outcome_unknown` / CLI exit 5; Decision 2: Option A postcommit
  supervisor reconciliation under retained enablement with fixed diagnostic
  supplement).
- `platform/ocean-os/docs/specs/2026-12-04-ocean-rooms-phase3-remote-resource-manifest.md`
  (all four §6 default rulings accepted: same-tailnet mTLS, independent
  operator bindings, folder + scoped `github_read` with factory ops deferred,
  and default §4.1 budgets/replay ceilings).
- `platform/ocean-os/ROADMAP.md` (marked Rooms Phase 3 rulings recorded).

Validation: `git diff --check`, verified parent manifests remain byte-unchanged.
