time: [05:26 EST] [2026-12-03] America/New_York (10:26 UTC)
agent: [codex] [factory run ocean-507-fc8183, attempt 1]
worktree: [factory/507-fix-the-tauri-2-event-bridge-bef-fc8183]
type: [fix]
area: [ocean-surface] [tauri event bridge]

Issue #507. Surface now awaits Tauri's event registration result and sends
the menu and deep-link readiness commands only after the matching listener
registers. Failed admissions remove the webview callback. Scoped path listener
disposal detaches the callback and unlistens even when admission completes late.
The native shell continues to own startup replay, and the existing command
registry handles Toggle Rooms.

Validation from `apps/ocean-surface`:

- `node --test scripts/native-events.test.mjs` passed 10 tests for delivery,
  readiness and queued replay, failed registration, and listener cleanup.
- `cargo fmt -p ocean-surface-ui -- --check` and
  `cargo fmt --manifest-path crates/ocean-tauri/Cargo.toml -- --check` passed.
  `cargo fmt --all -- --check` flagged existing formatting in Ocean OS files.
- The isolated `host.rs` probe with cached wasm-bindgen 0.2.126 passed
  `cargo +1.97.0 check --target wasm32-unknown-unknown --offline -j 2` and
  `cargo +1.97.0 test --lib --offline -j 2` (15 tests, including non-Tauri
  listener no-ops). The temporary probe used a stub host detector.
- The locked UI test, WASM check, Clippy and Tauri check stopped at dependency
  resolution. The cache lacked `console_log` and `git2`, and this session
  could not resolve `index.crates.io`. Live macOS menu acceptance remains
  unverified pending a fresh native build in a dedicated macOS login.
