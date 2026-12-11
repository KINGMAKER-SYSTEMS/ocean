time: [23:55 2026-12-10] [America/New_York]; observed UTC: 2026-12-11T04:55:39.802505+00:00
agent: Codex, factory recovery builder
worktree: codex/pr664-recovery-dec11
type: bug report, handoff
area: backend, testing, review

# PR664 policy and retained-body reconciliation

Reconciled frozen `0ca05cdb8cc7ce51c8185ed83ad58e463dafd62f` with canonical main `175b6c66bd414a6389ad6ed8fffb75bad91fcba7` after merged PR677 introduced complete-body retention. The one source conflict now feeds the existing bounded legacy transport into main's complete-only exact-byte artifact publication. Main's session capability binding remains byte-identical. Public-document transport still rejects nonpublic destinations in the actual resolver, checks every redirect, disables proxies, and permits at most five redirects; legacy retains ten redirects and loopback under the existing dispatch/permission scope.

Added a registered-tool integration fixture: the public helper refuses loopback; the legacy registered tool follows a loopback redirect, retains its exact binary decoded body and advertises an artifact id. Registered read recovers the bytes after the listener closes, so recovery cannot refetch or substitute the rendered excerpt. Updated runtime and parent guidance to describe the merged retention contract and structured artifact/id recovery. Separate PR676 coverage was not folded into this branch.

## Verification

- `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests -- --test-threads=1`: all 15 passed, including public/private literals, mixed resolver answers, redirected destinations, five/six public hops, ten legacy hops, deadline and body/capture limits.
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring web_fetch_legacy_redirect_retains_exact_body_under_public_policy_split -- --exact`: one passed.
- `cargo xtask docs-check`: passed (32 packages, 178 active Markdown files, 257 local links).
- Scoped rustfmt checks on web_fetch.rs and artifact_spill_wiring.rs; staged/unstaged diff whitespace checks: passed.
- The first shared-target attempt reused PR676's ten-test binary and lacked the public helper in its linked library. That result was rejected as stale evidence. Refreshing source mtimes only in this owned runtime tree forced compilation from this path; the fresh logs show all 15 expected policy tests and the new integration passing. No shared cache cleanup or other worktree modification occurred.
- Tests used one Cargo job after explicit compiler handoff, synthetic absolute auth/config/XDG paths with HOME preserved, disposable loopback/storage fixtures and 45 GiB available storage at preflight. Existing hashline dead-code warnings remain.

## Handoff and holds

Both parent histories and all existing immutable events are preserved. Independent exact-head review and hosted Build Ocean/Build Surface checks remain release-owner steps. Issue54's current-head approval hold remains; source acknowledgement is not maintainer approval. This does not wire a public-document extraction caller or change other daemon fetch policies. No push, merge, deployment or live public-network acceptance was performed.
