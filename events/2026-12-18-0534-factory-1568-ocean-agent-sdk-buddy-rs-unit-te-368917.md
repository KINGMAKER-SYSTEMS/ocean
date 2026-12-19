# ocean-agent-sdk buddy.rs: direct unit test for phone_unavailable_error

- worktree: factory/1568-ocean-agent-sdk-buddy-rs-unit-te-368917 (off main 8f8ddb4e)
- date/time: 2026-12-18 05:34 UTC
- agent: glm-rt (claude sonnet, AgentsWorld factory run ocean-1568-368917)
- type: test
- area: platform/ocean-os/crates/ocean-agent-sdk (Buddy wire contract)

- `crates/ocean-agent-sdk/src/buddy.rs` tests module: added a direct unit test for
  `BuddyCard::phone_unavailable_error(id)`, the documented first failure path, which previously had only
  indirect coverage through the phone-unavailable.json fixture. The test pins the kept `Uuid`, the
  `ErrorCard` kind, the exact title "Photo was not attached.", a `Some` detail mentioning the iPhone,
  empty actions, and a serde_json serialize/round-trip without error. Test-only change, no production
  code edits.
- Validation: `cargo test -p ocean-agent-sdk --lib phone_unavailable_error` from platform/ocean-os:
  1 passed, 0 failed; `cargo fmt -p ocean-agent-sdk -- --check` clean.
