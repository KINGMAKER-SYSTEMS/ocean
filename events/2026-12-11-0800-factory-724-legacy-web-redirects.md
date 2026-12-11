# Registered legacy web redirect recovery (#724)

- date: 2026-12-11
- time: 08:00 UTC
- agent: codex (codex)
- worktree: factory/724-cover-legacy-web-redirects-and-e-82220d
- type: test
- area: ocean-runtime web fetch artifacts
- change: Registered loopback redirects retain exact HTML/CRLF/invalid-UTF-8/NUL
  bytes for paged readback after listener closure; ten redirects succeed with the
  original URL header and complete metadata, eleven fail without a target connection.
- validation: Fresh worktree-owned compilation with HOME preserved and disposable
  synthetic auth/config paths. `cargo test --locked -p ocean-runtime --test
  artifact_spill_wiring web_fetch_ -- --test-threads=1`: 2 passed both with the
  pre-#717 web_fetch.rs from origin/main's parent and restored origin/main (#717).
  `cargo xtask docs-check`, scoped `rustfmt --edition 2021 --check` and
  `git diff --check` passed. No policy helpers, production or workflow changes.
- holds: Required builds and issue #54 current-head maintainer approval remain;
  no merge, deployment or public-network acceptance authorized.
