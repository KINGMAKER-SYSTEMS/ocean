# Surface Computers view: watch every agent's box, take one over

- worktree: ec/ocean-vm-surface-boxes
- date: 2026-12-21
- time: 08:50 EST
- agent: Claude Code (claude-opus-5-5)
- type: feature
- area: apps/ocean-surface (ocean-surface-ui computers.rs + app.rs wiring, ocean-surface-proxy routes, styles/observatory.css, AGENTS.md)
- validation: `cargo fmt --check` (pass); `cargo test -p ocean-surface-ui` (1276 unit + integration tests pass, 8 new in computers); `cargo clippy -p ocean-surface-ui -- -D warnings` (pass); `cargo clippy -p ocean-surface-ui --all-targets -- -D warnings` (fails only on 18 pre-existing test-code lints in daemon.rs, rooms.rs, observatory/domain.rs, none in changed code); `cargo test -p ocean-surface-proxy` (95 pass); `cargo clippy -p ocean-surface-proxy --all-targets -- -D warnings` (pass); `cargo check -p ocean-surface-ui --target wasm32-unknown-unknown` (pass); `trunk build` dev bundle served by the debug proxy against a static fake daemon: grid, focus, error path, Escape order checked in a browser.

Adds a Computers view: a grid of each browser-pool box's view-only noVNC frame, a focused view, and Take over / Hand back through the daemon's takeover routes. The proxy carries the three new routes exactly. No CSP change: the enforced policy has no frame-src.

Follow-up (09:30 EST, coordinator decisions): takeover is operator authority. The web proxy attaches the
operator key to both takeover routes (503 before forwarding when the key is unreadable; nothing with login
off); the Tauri shell gains `browser_takeover` / `browser_hand_back` owner-mutation kinds (no body). While a
box is held the view re-POSTs takeover every 45s; leaving it, closing or unmounting sends DELETE best
effort; a failed heartbeat shows the error and falls back to the view-only frame.
Validation: `cargo test -p ocean-surface-ui` (1281 pass, 13 in computers); `cargo clippy -p ocean-surface-ui -- -D warnings` (pass; `--all-targets` still only the 18 pre-existing lints); `cargo test -p ocean-surface-proxy` (96 pass); `cargo clippy -p ocean-surface-proxy --all-targets -- -D warnings` (pass); `cargo check -p ocean-surface-ui --target wasm32-unknown-unknown` (pass); in `crates/ocean-tauri` `cargo test --lib` (147 pass, 11 owner_mutation), `cargo clippy --all-targets -- -D warnings` (pass), `cargo fmt --check` (pass).

Follow-up (10:00 EST, contract change): the box list carries only `vnc_view_url`; the interactive `vnc_url` comes only in the takeover and heartbeat answers. The view shows it only while holding the box, drops it on hand back, leave, close or failure, and hands back at once if control is granted without a usable link.
Validation: `cargo test -p ocean-surface-ui` (1283 pass, 15 in computers); `cargo clippy -p ocean-surface-ui -- -D warnings` (pass; `--all-targets` only the 18 pre-existing lints); `cargo test -p ocean-surface-proxy` (96 pass) and proxy clippy `--all-targets` (pass); `cargo check -p ocean-surface-ui --target wasm32-unknown-unknown` (pass); `crates/ocean-tauri` `cargo test --lib` (147 pass) with a temporary stub `dist/index.html`, deleted afterwards.

Follow-up (10:30 EST, independent review): a Take over that answers after the operator left the box, or after unmount, is handed straight back. Heartbeats use the refresh-only POST `{"refresh":true}` (fixed Tauri kind `browser_takeover_refresh`; the proxy forwards only empty/`{}` or that fixed object); a refresh 409 drops the hold quietly, and with no confirmed refresh for 105s the view drops the hold without POSTing. Both noVNC frames are sandboxed (`allow-scripts allow-same-origin allow-pointer-lock allow-forms`) with `referrerpolicy="no-referrer"`. AGENTS.md records the 2026-12-21 owner-mutation decision with its threat-model notes, and the mixed-content limit.
Validation: `cargo test -p ocean-surface-ui` (1288 pass, 20 in computers); UI clippy (pass; `--all-targets` only the 18 pre-existing lints); `cargo test -p ocean-surface-proxy` (97 pass) and proxy clippy `--all-targets` (pass); wasm32 check (pass); `crates/ocean-tauri` `cargo test --lib` (148 pass), clippy `--all-targets` (pass), fmt (pass), with a temporary stub `dist/index.html` deleted after; browser check of the sandbox with a fake pool page (pointer, keys, form work; popup and top navigation blocked).
