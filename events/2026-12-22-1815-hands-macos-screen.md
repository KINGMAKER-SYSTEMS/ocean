# Add a real macOS screen for computer control

- worktree: hands-mac-1222
- date: 2026-12-22
- time: 18:15 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands macos
- validation: on a GitHub-hosted Mac (macOS 26, arm64): `crates/ocean-hands/scripts/macos-e2e.sh --test-threads=1`, twelve times in a row; `cargo test --locked -p ocean-hands --features macos,linux --lib --test core_run --test tools`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings` with those features and with none; `cargo fmt --check`; `cargo xtask docs-check`.

Added `src/backend/macos/` behind a `macos` feature that is off by default: frames with ScreenCaptureKit, controls over the Accessibility API, input with CGEvent, and a listen-only event tap so that Esc twice or the user's own mouse stops the agent. The parts both screens use moved from `backend/linux/` up to `backend/`.

The real screen showed two faults that ordinary tests did not. Letting go of a modifier left it down for the system. And the system's "current keyboard layout" stays at the first answer in a program without an event loop, so after a switch to a French keyboard cmd+a went out as cmd+q; the user's saved setting is read instead.

Not included: pointer input in background mode, blacking out a password field in the frame (its text is never read), and the full control list of Electron apps. Signing and the two system permissions are up to the person who installs it.
