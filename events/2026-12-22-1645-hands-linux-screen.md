# Add a real Linux (X11) screen for computer control

- worktree: hands-linux-1222
- date: 2026-12-22
- time: 16:45 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands linux
- validation: on Debian 13 (arm64): `crates/ocean-hands/scripts/linux-e2e.sh`, `cargo test --locked -p ocean-hands --features linux --lib --test core_run --test tools`, `cargo clippy --locked -p ocean-hands --features linux --all-targets -- -D warnings`; on macOS the same tests and clippy with and without the feature; `cargo fmt --check`; `cargo xtask docs-check`.

Copied Freefall's X11 and AT-SPI code into `src/backend/linux/`, behind a `linux` feature that is off by default. Wayland is not included and gives a clear error.

Changed from the source: a new or resized window is blacked out before the app draws again (the X server fills it from the screen, so for about 20 ms a one-app frame showed the window on top of it); a click or key goes out only if the bound app's window would get it; held keys are tracked and let go; keys borrowed for unusual characters are given back.
