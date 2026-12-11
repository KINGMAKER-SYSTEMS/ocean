time: [23:22 2026-12-10] [America/New_York]; observed UTC: 2026-12-11T04:22:07.534231+00:00
agent: Codex, factory recovery builder
worktree: codex/pr405-store-recovery-dec11
type: bug report, handoff
area: backend, testing

# PR405 bounded store recovery

Recovered from original PR405 head `7fb8d28789412bbcd92da21244bbd5215ae09c02` under [release-owner custody](https://github.com/KINGMAKER-SYSTEMS/ocean/pull/405#issuecomment-7609603371). This commit preserves that ancestry; it does not reconcile the old multiplayer snapshot with main or the latest multiplayer-phase1 branch.

[Build Ocean run 47013711159](https://github.com/KINGMAKER-SYSTEMS/ocean/actions/runs/47013711159/job/143937868763) failed on the missing `pr:` field label in `factory_jobs.rs`. Repairing that exposed an existing borrowed BoardEvent fixture mismatch, malformed index DDL, a legacy-store index created before its new columns, and absent expected-OID/PR validation. The repair stays within the store module and its owning guide: valid leases require a nonzero signed-SQLite-range PR and two 40-character hexadecimal OIDs before mutation; existing no-lease completion behavior stays intact. Disposable legacy-row reopen now preserves its data and creates the index after migration.

## Validation

- Baseline after compile-only repairs: all 12 factory-job fixtures failed near `ON` in malformed index DDL.
- After correcting only that DDL syntax: 10 passed; existing legacy reopen failed `no such column: pr`, and invalid-OID refusal failed.
- Added PR-bounds regression failed on accepted PR zero before the validation fix.
- Final `cargo test --locked -p ocean-store factory_jobs::tests -- --test-threads=1`: 13 passed, including unchanged job/attempt/write counters for invalid leases, positive boundary and disposable legacy reopen.
- Final `cargo test --locked -p ocean-store -- --test-threads=1`: 360 passed.
- `cargo build --locked -p ocean-factory`: passed.
- `cargo test --locked -p ocean-factory -- --test-threads=1`: 27 passed; gate fixtures are synthetic/disposable, not hosted canary proof.
- `cargo xtask docs-check`: passed (32 packages, 169 active Markdown files, 208 local links).
- Scoped `rustfmt --check --edition 2021 crates/ocean-store/src/factory_jobs.rs` and `git diff --check`: passed.
- Mini used the exclusively assigned root342 target with one Cargo job and synthetic absolute auth/config/XDG paths, preserving HOME. Storage was checked at 54 GiB before the first build and 51 GiB during validation; no shared cache cleanup or installed binary change occurred.

## Release limits

[Issue396](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/396) remains incomplete and explicitly DO NOT MERGE into main. The latest-multiplayer base requirement, dispatch-to-gate wiring, authenticated evidence/credential provenance, real protected canary and all unrelated PR405 review findings remain unresolved. This scoped verification does not substitute for the issue-wide daemon/store/factory acceptance suite: daemon tests and full hosted Build Ocean were not run in this worker. Independent final-head review and hosted checks remain separate release-owner work. No push, merge, deployment, live daemon/Python factory change or live canary was performed.

The nearest store devlog documents lease validation, legacy migration and narrow verification. Parent indexes and factory guidance remain unchanged because their ownership and unwired-gate contracts are unchanged. Existing events and legacy events.md were not edited.

## Coordinated backlog history

The release owner [closed superseded PR640](https://github.com/KINGMAKER-SYSTEMS/ocean/pull/640#issuecomment-7609491564) at unchanged `0f2f51db` after publishing successor [PR676](https://github.com/KINGMAKER-SYSTEMS/ocean/pull/676) at `3737730e` for issue661. The owner reported 28 targeted tests and hosted Build Ocean passing, with Surface scope-skipped; PR676 remains approval-held and issue521 is not complete pending that merge. This records the prior closure without changing PR676's frozen event or head; it is not a delivery/deployment claim.
