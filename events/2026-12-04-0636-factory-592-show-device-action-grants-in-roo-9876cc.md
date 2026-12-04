# Include Room device action wire fixtures (#592, PR #605)

date: 2026-12-04
time: 06:36 EST (America/New_York)
agent: codex (factory run ocean-592-9876cc, attempt 2)
worktree: factory/592-show-device-action-grants-in-roo-9876cc
type: review-fix
area: ocean-daemon Room wire fixtures and Surface decoders

Review of `8a3bfdf9` found three missing preview and binding fixtures and a
stale empty binding fixture. Added the empty and populated package previews
and the populated binding response. Refreshed the empty binding response for
the fixture's updated capability declarations and operator decision.

## Validation

The daemon generator command
`OCEAN_UPDATE_WIRE_FIXTURES=1 cargo test --locked -p ocean-daemon --bin ocean-daemon room_wire_fixtures`
and the same test without update mode stopped before compilation because Cargo
could not fetch `ahash` 0.8.12. A local vendor-source retry lacked `livekit`.
`cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui wire_fixtures`
also stopped before compilation because the `console_log` index entry was
unavailable and crates.io DNS failed. Daemon and Surface Clippy hit those same
dependency blockers.

An offline scratch harness used the daemon preview and binding handlers, the
SQLite Room store, and the fixture test's seed and writer to generate the four
responses. A second run matched all four files byte for byte. The harness
asserted two eligible declarations in the preview, one held grant in the
binding, empty lists without a registry, and no SSH execution details. An
offline Surface harness ran the existing package preview, binding, and fixture
inventory tests against the files. All three passed, including the legacy
missing-field checks. Repository-level suite results remain unverified.

Targeted `rustfmt --edition 2021 --check --config skip_children=true` for all
Rust files in the issue diff passed. Workspace `cargo fmt --all -- --check`
flagged existing formatting in `ocean-hashline`, `ocean-oauth` and `ocean-tui`.
`git diff --check` passed.
