# Unit-test the room GitHub read tool against a loopback fake origin

- date: 2026-12-13
- time: 07:50 UTC
- worktree: factory/913-ocean-daemon-room-github-read-rs-8852ad
- agent: ocean-glm (glm-5.4)
- type: test
- area: platform/ocean-os/crates/ocean-daemon

Issue KINGMAKER-SYSTEMS/ocean#913. `platform/ocean-os/crates/ocean-daemon/src/room_github_read.rs`
gained a `#[cfg(test)] mod tests`. The tests build a real `RoomTurnBinding` on a disposable
Local room fixture and point `tool_for` at a loopback `TcpListener` served by `axum::serve`
(no mock-server dependency was needed). They cover: `granted_tool` returns `None` without a live
`github_read` grant; a normal JSON reply comes back projected and token-redacted with the
bearer sent to the fake origin; a body above `MAX_RESPONSE_BYTES` is refused as
`response_too_large`; and non-2xx statuses (404, 500, 302) are reported as error results.

No production code changed. `crates/ocean-daemon/AGENTS.md` notes the new module tests.

Validation: `cargo test -p ocean-daemon room_github_read` (four tests, no network access),
`rustfmt --check` on the module, and the pre-existing `github_read` filter in `room_tools`
still passing.
