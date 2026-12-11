time: [11:06pm EST] [12-10-26] / 2026-12-11T04:06Z
agent: Codex desktop, factory recovery builder
worktree: codex/issue661-body-retention-dec11
type: [feature-request], [handoff]
area: [backend], [testing]

Issue #661 completes #521's remaining body-retention slice on canonical
0653aa54c76e55b0827912d87bbce40b7293818c, after merged #660/#662.
Only complete same-GET decoded bytes, including empty/exact-cap bodies, enter
the existing session artifact store. Registered read uses the same store and
raw byte offsets; durable recreation preserves invalid UTF-8, NUL, markup and
multibyte bytes. Partial, disabled, unbound or unavailable storage cannot claim
recovery; evicted URIs fail readback. Capture/range/timeouts and bounded metadata
remain intact. No artifact API, dependency, permission or request expansion.

Red proof: the registered roundtrip failed on unchanged main at missing retained
URI. Before freeze, all 10 web-fetch unit tests and both new registered tests
passed, including base64 ranges 0/1/7 and a preview above the generic spill threshold.
Final checks: locked runtime web-fetch unit group, full artifact_spill_wiring,
cargo xtask docs-check, scoped rustfmt and git diff --check.
Tests use loopback only, jobs1, isolated absolute auth/config/XDG paths, unchanged
HOME and exclusive root342 compiler-cache custody; Mini had 54 GiB free before
compilation. All source/docs/event changes remain under the issue's 400-line cap.

Related recovery history: root independently audited and closed parent PR #613
as superseded by merged #616/#617 and safeguards #619/#621 (comment 7609392598).
Its old fd765451 head was unchanged and was not merged. PR #640 is not claimed
closed here; its source supplied no unique requirement beyond #660 and #661.
Existing frozen branches and histories were preserved. Root owns release after
independent exact-head review, required builds and current-head approval; operator
holds remain. This record claims no push, merge, deployment or live verification.
