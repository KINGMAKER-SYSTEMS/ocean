# Unit-test split_host in ocean-daemon host_guard.rs (#1459)

- worktree: factory/1459-ocean-daemon-host-guard-rs-unit-9461a4
- date: 2026-12-17
- time: 15:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon host_guard` run from
  platform/ocean-os; `cargo fmt --check -p ocean-daemon`.

Added two tests to the existing `#[cfg(test)]` module of `host_guard.rs` that
call `split_host` directly: accepted forms (names, IPv4, bracketed IPv6, ports,
trailing dot) and rejected forms (bad brackets, empty or non-numeric ports,
bare `.`, `:80`, and `/ ? #` or space). No production lines changed.
