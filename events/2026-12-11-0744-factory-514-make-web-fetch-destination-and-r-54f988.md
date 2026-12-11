# Issue #514 — explicit bounded fetch policy

- date: 2026-12-11
- time: 07:44 UTC
- worktree: factory/514-make-web-fetch-destination-and-r-54f988
- agent: codex-rt (codex)
- type: feature
- area: platform/ocean-os/crates/ocean-runtime/src/tools/web_fetch.rs

Factored the existing GET and decoded-body capture into bounded transport with
explicit legacy and public-document policies. Legacy retains Reqwest's default
ten redirects and local/proxy scope. Public-document checks destinations and
redirects, uses only verified DNS answers, and disables proxies. The daemon
Room policy deliberately permits private IPv4 and is not applicable. Requested
and final URLs are available to future citation callers. No document extractors
were wired; independent destination-policy review remains a prerequisite.

Validation: cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests
(14 passed); cargo fmt -p ocean-runtime -- --check; git diff --check.

Lint: cargo clippy --locked -p ocean-runtime --lib --tests --no-deps passed
with existing warnings outside web_fetch.rs.
