# Unit-test is_session_id in ocean-surface-ui daemon.rs (#1476)

- worktree: factory/1476-ocean-surface-ui-daemon-rs-unit-9f061f
- date: 2026-12-17
- time: 15:55 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui
- validation: `cargo test --locked -p ocean-surface-ui --bin
  ocean-surface-ui is_session_id` (1 passed), run from apps/ocean-surface;
  `cargo fmt --check -p ocean-surface-ui` clean; `cargo clippy --locked -p
  ocean-surface-ui --tests` exits 0 with only pre-existing warnings.

Added `is_session_id_accepts_uuids_and_rejects_look_alikes` to the existing
`#[cfg(test)]` module of `ocean-surface-ui/src/daemon.rs`, calling
`is_session_id` directly: it accepts a lowercase and an uppercase UUID;
it rejects 35- and 37-character strings, a UUID with a hyphen moved off the
8/13/18/23 grid, a non-hex `g` where a digit belongs, a UUID whose hyphens
are replaced by hex digits, and a 36-byte string containing a multibyte
character (35 chars). No production lines changed.