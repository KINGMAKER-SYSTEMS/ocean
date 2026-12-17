# Restore build-only automatic CI to the authorized Build scope

- worktree: factory/712-restore-automatic-ci-to-the-auth-bdee21 (off main 49f1ea86)
- date/time: 2026-12-17 21:05 UTC
- agent: ocean-glm (Ocean glm, AgentsWorld factory run ocean-712-bdee21, attempt 1)
- type: fix (verified delivery-path regression repair, issue #712)
- area: .github (root Build workflow, scope contract, automatic-trigger allowlist)

- PR #682 (e61e7817) added broad automatic `ocean-tui`/`ocean-daemon` test suites, a 16-entry
  daemon skip list, and raised Build Ocean's timeout from 40 to 60 minutes, contradicting the
  standing build-only CI instruction and the root AGENTS.md contract. Restored
  `.github/workflows/ci.yml` to the authorized scope: automatic `pull_request`/`push: [main]`
  triggers, read-only permissions, same-ref cancellation, scope selection plus the two named
  build jobs `Build Ocean` (timeout restored to 40) and `Build Surface` (unchanged), with their
  locked builds, visible compiler failures, Surface artifact builds, and `workflow_dispatch`
  retained. Removed only the `Test TUI`/`Test daemon` steps and the skip list.
- Kept all substantive test fixes on main untouched and the release workflows unchanged.
- Added `.github/automatic-triggers.json`, the single readable allowlist of automatic triggers,
  with a comment naming the authorization source (john, console, issue #712), and
  `.github/test-automatic-triggers.py`, which hard-fails if any workflow in `.github/workflows/`
  declares an automatic trigger (`pull_request`, `pull_request_target`, `push`, `schedule`,
  `workflow_run`) outside the allowlist. `auto-release.yml`'s pre-existing release-contract
  schedule and `release.yml`'s `push: tags: [v*]` are pre-authorization, listed unchanged.
- Added `.github/test-build-only-ci.py`: red against main's regressed ci.yml, green after the
  restore. It pins job names, `timeout-minutes: 40`, the absence of `cargo test`/`--skip`, the
  automatic triggers, the preserved build steps, and read-only permissions/same-ref cancellation.
- Aligned `.github/AGENTS.md` with the build-only contract, replacing the PR #682 devlog clause;
  recorded the new checks under Verification.
- Scope audit for the same regression (reported for the operator to re-authorize or leave off):
  the dropped-scope audit found no other scope removed by PR #682 — it changed only Build Ocean
  (tests + timeout); `Build Surface` kept its full surface artifact scope and the scope job's
  selection logic is unchanged. The `packages/ocean-agents/` and `org/` scope exemptions in
  `build-scope.py` predate the regression and are unchanged.
- Validation: `actionlint .github/workflows/ci.yml` clean; red proof on regressed ci.yml
  (3 failures), green after restore; `.github/test-automatic-triggers.py` red when ci.yml's
  allowlist entry was emptied, green restored; existing `.github/test-build-scope.py` green.
