# Issue #723 — bounded public-document transport

- date: 2026-12-11
- time: 08:00 UTC
- worktree: factory/723-factor-bounded-web-transport-and-920147
- agent: codex
- type: security
- area: ocean-runtime web_fetch

Reconciled frozen #664 transport/tests with #717 on origin/main: public fetches
allow five redirects, disable proxies/Referer, and check initial/redirect URLs
and complete connector DNS answers. Legacy retains ten hops and local/proxy
access; exact complete-body artifact publication and session binding remain.
No extraction callers, registrations, daemon policy or immutable history changed.
Validation: `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests -- --test-threads=1`
(16 passed); `cargo xtask docs-check` passed. The exact five/six-hop test failed
with a temporary ten-hop limit; restored five before final rerun.
Final restored-source rerun: 16 passed. `cargo xtask docs-check` passed again.
Final checks passed: scoped Rust 1.97 rustfmt, `git diff --check`, and
`cargo clippy --locked -p ocean-runtime --lib --no-deps`.
Required builds and issue #54 current-head maintainer approval hold remain.
