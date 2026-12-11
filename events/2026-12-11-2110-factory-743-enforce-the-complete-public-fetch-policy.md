# Enforce the complete public fetch policy

- date: 2026-12-11
- time: 21:10 UTC
- agent: codex
- worktree: factory/743-enforce-the-complete-public-fetc-24d3dd
- type: security
- area: platform/ocean-os/crates/ocean-runtime

`PublicResolver<SystemResolver>` now validates the connector's actual DNS answer:
empty, private-only and mixed public/private answers fail, and the connector
receives exactly the checked addresses. Public-document transport keeps
credential-free HTTP(S) URL validation on the initial URL and every redirect,
permits five redirects and refuses the sixth before connecting, and disables
proxies and automatic Referer forwarding. Legacy keeps ten redirects with its
local/proxy behavior. `fetch_public_document` exposes the finished policy with
production limits and returns `BoundedFetch` for `SourceCitation`.

Validation: `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests -- --test-threads=1`
(21 passed), five/six-hop regression fails with a ten-hop limit and passes with
five, `cargo xtask docs-check`, scoped rustfmt, `git diff --check`.
