# Follow-up for PR #1407: diagnose the Cargo failures and rerun the targeted Observatory tests and daemon Clippy

- worktree: factory/1428-follow-up-for-pr-1407-diagnose-t-5d48fe
- date: 2026-12-17
- time: 18:21 UTC
- agent: ocean-glm (Ocean glm/glm-5.3-flash)
- type: build
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon observatory_adapter::tests` — 13 passed, 0 failed; `cargo test --locked -p ocean-daemon --bin ocean-daemon observatory` — 43 passed, 0 failed; `cargo clippy --locked -p ocean-oauth -p ocean-agent --no-deps -- -D warnings` — reproduced 2 errors, 8 errors on current `origin/main` checkouts

Follow-up for attempt 2 of PR #1407, which reported exit 101 from the
targeted Observatory test and daemon Clippy on a conflicted checkout.

Diagnosis (no source change; PR #1407 landed as 9c2fd807 before this run):

1. The exit-101 test failure was environmental, not a code defect. The
   attempt ran with `TMPDIR` pointing at a 96-byte scratch path inside a
   75-byte worktree path, which exceeds macOS `sockaddr_un::sun_path`
   (104 bytes); the `sccache` rustc wrapper configured in the operator's
   `~/.cargo/config.toml` fails with "path must be shorter than SUN_LEN"
   and every cargo build exits 101 before any test compiles. Pointing
   `TMPDIR` at a short path (`/tmp`) makes the same command pass.
2. With the environment fixed, the PR's own test passes on the exact
   merged head: `cargo test --locked -p ocean-daemon --bin ocean-daemon
   observatory_adapter::tests` — 13 passed, 0 failed (1405 filtered).
3. Daemon Clippy also failed before ocean-daemon itself compiled: on
   1.97.0 with `-D warnings`, `ocean-oauth` (lib) errors (privilege
   inversion `ChatGptIdClaims` in `providers.rs`) and `ocean-agent`
   (lib) errors (8 lints, incl. `type_complexity` in `session/mod.rs`
   from be794014, landed 2026-12-13) abort dependency compilation. The
   debt reproduces on plain `origin/main` checkouts (1428-5d48fe and
   1353-8b5f33) with no PR changes applied, so it is not introduced by
   #1407 and is not fixed by re-rolling the attempt.

Result: no repository change made; the PR's work is verified green at
its merged head once the scratch-path environment is corrected. The
cross-crate Clippy debt (ocean-oauth, ocean-agent) and the wider
main-tree lint debt (hub_relay.rs, persistent_rooms.rs, room_mail_dispatch.rs,
room_attachments.rs, main.rs, model_catalog.rs, model_picker.rs,
local_model_discovery.rs, room_summary.rs, room_github_read.rs,
room_agent_schedule.rs, device_actions/registry.rs, project_registry.rs)
remain open and are tracked in the follow-up summary.
