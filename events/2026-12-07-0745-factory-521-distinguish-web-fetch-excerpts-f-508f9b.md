---
date: 2026-12-07
time: "07:45 UTC"
agent: codex (codex)
worktree: factory/521-distinguish-web-fetch-excerpts-f-508f9b
type: fix
area: ocean-runtime web fetch
---

## Issue #521 — rendered excerpt versus response capture

Report the half-open UTF-8 byte range of the rendered excerpt independently
of response-body capture failure. The bounded metadata recovery notice refers
to the raw decoded response artifact using byte offsets, not rendered text.
Bind the web-fetch producer to the existing session artifact store when the
artifact capability is enabled. Complete bodies are retained losslessly;
over-cap and interrupted responses have explicit unavailable recovery.

Preserve the existing request, user agent, connect/total deadlines and capture
budget. At the exact cap, finish only on EOF, evidence of overflow, or the
existing request deadline. Bound the visible excerpt so the recovery notice
fits the transcript; prevent re-spilling the transformed preview.

## Validation (from platform/ocean-os)

- `cargo fmt -p ocean-runtime -- --check`: passed.
- `git diff --check`: passed.
- `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests`:
  blocked before compilation. The configured sccache received operation not
  permitted; with `RUSTC_WRAPPER=`, crates.io DNS was unavailable. Offline
  retry using the local dependency cache failed resolving `chrono`.
- `cargo clippy --locked -p ocean-runtime --lib --tests -- -D warnings`:
  likewise blocked resolving `chrono` offline.

The new loopback fixtures cover exact-cap known/chunked lengths, interruption,
an exact-cap stall, a Unicode excerpt, complete-body unavailability without a
store, and binary recovery through registered read before and after registry
recreation. The existing synchronized oversized-body early-stop fixture is
retained and checks the exact prefix and incomplete-capture metadata. Runtime
compilation and test results remain unverified pending dependency access.
