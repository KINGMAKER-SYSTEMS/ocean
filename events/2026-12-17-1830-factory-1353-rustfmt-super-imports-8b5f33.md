# Rustfmt the `use super::` import block in ocean-daemon room_agent_schedule.rs (#1353)

- worktree: factory/1353-follow-up-for-pr-1336-run-rustfm-8b5f33
- date: 2026-12-17
- time: 18:30 UTC
- agent: ocean-glm (Ocean glm/glm-5.3-flash)
- type: format
- area: platform/ocean-os/crates/ocean-daemon
- validation: `rustfmt --edition 2024 --check
  crates/ocean-daemon/src/room_agent_schedule.rs` and
  `rustfmt --edition 2021 --check <file>` both clean on the new head;
  `cargo test --locked -p ocean-daemon room_agent_schedule` (6 passed,
  0 failed), run from platform/ocean-os.

Pre-existing deviation from PR #1336 (issue #1353): in
`crates/ocean-daemon/src/room_agent_schedule.rs` the `use super::`
block sorted `use super::AppState;` after
`use super::room_agent_authority::...`, which is what rustfmt with
style_edition 2024 (version-sorted, uppercase first) reorders; under
the workspace's edition 2021 rustfmt it was accepted, so `cargo fmt
--check` never caught it. Moved `use super::AppState;` to the top of
the `use super::` block (1 line changed, import order only). The
block is now clean under both style editions, so the order cannot
drift again regardless of when the workspace adopts style_edition
2024. Follow-up for CI: `.github/workflows/ci.yml` has no `cargo fmt
--check` job; the exact diff for a human with CI rights is attached
to the issue.
