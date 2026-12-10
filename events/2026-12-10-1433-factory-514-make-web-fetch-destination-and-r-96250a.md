# Make web fetch destination and redirect policy explicit

- date: 2026-12-10
- time: 14:33 UTC
- worktree: factory/514-make-web-fetch-destination-and-r-96250a
- agent: codex (codex)
- type: fix
- area: ocean-runtime web fetch destination policy (#514)

## Change

Factor bounded Reqwest transport out of `WebFetchTool::execute`, retaining
the existing dispatch, HTTP(S) ten-redirect, system proxy/DNS, loopback and
text-excerpt behavior. Add a public-document helper for future approved tool
callers: validate initial/redirect URLs and literal addresses, disable
proxies, and reject empty or nonpublic/mixed address answers in Reqwest's
connection resolver itself. Return requested and final URLs, terminal status,
bounded bytes and cap state. Preserve the whole-request timeout and partial
body semantics. Room fetch's intentionally broader intranet permission is
not applicable; no daemon fetchers or extraction callers were changed.

Independent destination-policy review checked pinned Reqwest and connector
behavior, URL checks, actual resolver custody, redirect limits and timeout
ownership. No blocking findings; this is an address-policy guarantee rather
than a guarantee about operator-defined network routing.

## Validation

- `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests`:
  9 passed. Deterministic URL, resolver and loopback-only socket fixtures cover
  nonpublic destinations, mixed answers, redirect refusal, relative and
  cross-host safe redirects, requested/final URLs, shared deadlines and caps,
  and legacy direct loopback and ten-hop redirect behavior.
- `cargo clippy --locked --no-deps -p ocean-runtime --lib`: passed.
- Broader `cargo clippy --locked --no-deps -p ocean-runtime --lib --tests`
  encountered an unrelated existing moved-value compile error in
  `tests/hashline_wiring.rs:775` (E0382); no web-fetch lint was reported.
- Changed-file rustfmt and `git diff --check`: passed.
- No dependencies or lockfiles changed.
