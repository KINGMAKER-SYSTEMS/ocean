# Unit-test valid_key in ocean-tauri room_consent.rs (#1477)

- worktree: factory/1477-ocean-tauri-room-consent-rs-unit-ebece3
- date: 2026-12-17
- time: 16:14 UTC
- agent: glm-studio (claude sonnet)
- type: test
- area: apps/ocean-surface/crates/ocean-tauri
- validation: `cargo test --locked -p ocean-tauri room_consent` (41 passed,
  0 failed, both new tests included), run from
  apps/ocean-surface/crates/ocean-tauri with the ignored `dist/index.html`
  stub present; `cargo fmt --check -p ocean-tauri` clean; `cargo clippy
  --locked -p ocean-tauri --tests` exits 0 with only the pre-existing
  ocean-providers rustls deprecation warning.

Added `valid_key_accepts_room_and_package_ids_up_to_128_bytes` and
`valid_key_rejects_empty_overlong_dot_and_off_alphabet_keys` to the existing
`#[cfg(all(test, any(unix, windows)))] mod tests` of
`crates/ocean-tauri/src/room_consent.rs`, calling `valid_key` directly: the
accept test covers `room-1`, `a_b.c` and a 128-byte key spanning the full
allowed alphabet (alnum, `-`, `_`, `.`); the reject test covers the empty
string, 129 bytes, `.`, `..`, `a/b`, `a\b`, `a b` and `é`. No production lines
changed. The surface devlog's room-consent verification bullet now names the
direct `valid_key` guard tests.
