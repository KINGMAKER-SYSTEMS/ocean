# Unit-test bounded_text in ocean-daemon room_profile.rs (#1474)

- worktree: factory/1474-ocean-daemon-room-profile-rs-uni-421bdf
- date: 2026-12-17
- time: 10:55 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon room_profile`
  (10 passed in the filtered module, including the new test), run from
  platform/ocean-os; `cargo clippy --locked -p ocean-daemon --tests` exit 0;
  `rustfmt --edition 2024 --check` clean in the added range (the file's other
  formatting diffs predate this branch — 16 hunks on the base, none new).

Added `bounded_text_trims_and_enforces_single_line_char_bounds` to the
existing `#[cfg(test)]` module of `ocean-daemon/src/room_profile.rs`, calling
`bounded_text` directly: surrounding whitespace is trimmed and the trimmed
value returned (`"  pivot  "` -> `"pivot"`); empty and whitespace-only
values are rejected; the bound counts chars not bytes ("ééé" is 3 chars /
6 bytes and fits max_chars = 3, "éééé" does not); inner control characters
(`\n`, `\t`) and `[` / `]` are rejected; and the error carries whichever
code the caller passed. No production lines changed.
