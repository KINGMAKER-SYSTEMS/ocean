# Bound device-action audit payloads and isolate quota replay (#598)

date: 2026-12-04
time: 10:21 UTC
agent: codex
worktree: factory/598-bound-device-action-audit-payloa-e53b97
type: fix
area: ocean-daemon/device_actions

Device-action audit records and Room lines retain a bounded argument shape and
slug names. Refusal records carry an empty reason. The new append-only audit
file is `device-actions-v2.jsonl`. Quota lookup uses the requester and grant's
UTC-day reservation count and latest timestamp. It also streams historical
usage from the original audit file, which remains the record of legacy attempts.

Validation

- Ten focused audit and quota tests passed in a scratch harness extracted from
  the changed Rust source and its unit tests. The fixtures covered oversized
  argument shapes, refusal volume above both former ceilings, reopened usage,
  cross-midnight accounting, overlap, and failed or torn appends. Harness
  Clippy passed with denied warnings.
- The changed file's rustfmt and `git diff --check` passed.
  `cargo fmt --all -- --check` reported pre-existing differences in hashline,
  OAuth, and TUI files.
- The locked daemon test, check, and Clippy commands stopped at dependency
  download. Cargo could not resolve `static.crates.io` for the uncached
  `ahash 0.8.12` archive.
- Reviewed the working diff for the quota and dispatch invariants. Independent
  review of the committed head remains pending for the merge workflow.
