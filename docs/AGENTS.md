# Migration documentation

## Purpose

Keep canonical repository routing, the public/private split and team setup discoverable.

## Ownership

- `MIGRATION.md` owns cutover and existing-work migration instructions.
- `SOURCE_RECONCILIATION.md` owns verified source-tip comparisons, unresolved divergence, and catch-up constraints.
- `FULL_TILT_RUNBOOK.md` owns the operator runbook for driving Ocean at high parallelism: crates, the unit-test program, CI seats and the build-only CI contract. Keep it aligned with `.github/AGENTS.md`, which owns the workflow itself.
- `VOICE_REALTIME_CODEX.md` owns the experimental codex-plan realtime voice provider: version and WebRTC constraints, provider/account env keys, the client `provider` field, manual acceptance and keeping the voice account out of AgentsWorld worker routing. Keep it aligned with `platform/ocean-os/crates/ocean-daemon/AGENTS.md`.
- `TEAM_ONBOARDING.md` owns the supported platform matrix and coworker acceptance path; distinguish released packages from unsigned desktop candidates. Installation, provider inference and multi-machine collaboration are separate evidence.

## Local Contracts

- Public code lands in `KINGMAKER-SYSTEMS/ocean`; private operational work lands in `KINGMAKER-SYSTEMS/ocean-private`.
- Do not publish historical mixed-repository branches or private PR discussions.
- Team setup distinguishes the daemon's persisted local owner (`/v1/me`) from
  invitation-derived shared membership. Do not make legacy `member.toml`
  preparation a desktop prerequisite or describe it as team authentication.

## Work Guidance

- Preserve source repositories and private history; port only selected public diffs.

## Verification

- Check local Markdown targets and repository routing against current remote metadata.

## Child devlog Index

- None.
