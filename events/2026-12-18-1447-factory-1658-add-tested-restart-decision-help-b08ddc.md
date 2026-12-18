# Unit-test /restart decision helpers in ocean-tui shell/restart.rs (#1658)

- worktree: factory/1658-add-tested-restart-decision-help-b08ddc
- date: 2026-12-18
- time: 14:47 EST
- agent: ocean-glm (glm-5.4) on maj (factory run ocean-1658-b08ddc, attempt 1)
- type: feature
- area: platform/ocean-os/crates/ocean-tui
- validation: from platform/ocean-os, `cargo test --locked -p ocean-tui --bin ocean-tui
  shell::restart` (6 passed, 0 failed); `cargo fmt -p ocean-tui --check` clean;
  `cargo clippy --locked -p ocean-tui --all-targets -- -D warnings` reports no
  diagnostic in `restart.rs` or `mod.rs` (the three remaining errors in `app.rs`,
  `workflow_graph.rs`, and `daemon_boot.rs` reproduce on the unmodified base under
  the local 1.97.0 clippy).

Added `crates/ocean-tui/src/shell/restart.rs` (and `mod restart;` in
`shell/mod.rs`) with four pure helpers for the later `/restart` command, split
out of #1649: `turn_blocks_restart` (the single refusal copy while a turn is
active), `daemon_is_current` (running `/health` `revision` against the last
field of `ocean-daemon --version`, both hex, neither `unknown`, either a prefix
of the other), `resolve_ocean_binary` (first `ocean` file on `PATH`, skipping
directories, else `~/.local/bin/ocean`, returned unchanged and never
canonicalized), and `restart_argv` (`resume::build_argv` unchanged). No slash
command, process spawn, or `App::run` change. The module is declared `#[cfg(test)]`
in `shell/mod.rs` because the helpers have no production caller until the
`/restart` command lands; without the gate `clippy --all-targets -D warnings`
rejects the dead code, and the issue forbids `allow(dead_code)`. The wiring task
only needs to drop that attribute. Tests build fixtures under
`std::env::temp_dir()` and set no environment variables.
