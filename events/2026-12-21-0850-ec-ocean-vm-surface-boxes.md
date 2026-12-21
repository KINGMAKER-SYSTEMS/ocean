# Surface Computers view: watch every agent's box, take one over

- worktree: ec/ocean-vm-surface-boxes
- date: 2026-12-21
- time: 08:50 EST
- agent: Claude Code (claude-opus-5-5)
- type: feature
- area: apps/ocean-surface (ocean-surface-ui computers.rs + app.rs wiring, ocean-surface-proxy routes, styles/observatory.css, AGENTS.md)
- validation: `cargo fmt --check` (pass); `cargo test -p ocean-surface-ui` (1276 unit + integration tests pass, 8 new in computers); `cargo clippy -p ocean-surface-ui -- -D warnings` (pass); `cargo clippy -p ocean-surface-ui --all-targets -- -D warnings` (fails only on 18 pre-existing test-code lints in daemon.rs, rooms.rs, observatory/domain.rs, none in changed code); `cargo test -p ocean-surface-proxy` (95 pass); `cargo clippy -p ocean-surface-proxy --all-targets -- -D warnings` (pass); `cargo check -p ocean-surface-ui --target wasm32-unknown-unknown` (pass); `trunk build` dev bundle served by the debug proxy against a static fake daemon: grid, focus, error path, Escape order checked in a browser.

Adds a Computers view: a grid of each browser-pool box's view-only noVNC frame, a focused view, and Take over / Hand back through the daemon's takeover routes. The proxy carries the three new routes exactly. No CSP change: the enforced policy has no frame-src.
