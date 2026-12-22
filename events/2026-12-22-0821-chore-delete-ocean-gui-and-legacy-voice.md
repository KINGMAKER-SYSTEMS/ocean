# Delete the GPUI desktop app and the old JavaScript voice client

- worktree: chore/delete-ocean-gui-and-legacy-voice
- date: 2026-12-22
- time: 08:21 UTC
- agent: Claude Opus 5.6
- type: refactor
- area: ocean-surface `crates/ocean-gui`, `legacy-voice`, docs
- validation: `cargo metadata --locked` in `apps/ocean-surface` and `crates/ocean-tauri`; lockfile compared package by package; `cargo tree` for the proxy (macOS, Windows, Linux) and the web UI identical before and after; `rustfmt --check` on the edited Rust files; `.github/test-build-scope.py`, `.github/test-release-workflow.py`; `node scripts/surface-scripts.test.mjs`, `surface-auto-deploy.test.mjs`, `sw-wasm-magic.test.mjs`, `native-events.test.mjs`; `packaging/test_desktop.py`. Nothing was compiled.

The GPUI app had been abandoned since 2026-07-21, was not built by CI and had no dependents; the shipped desktop app is `ocean-tauri`. The JavaScript voice client was kept only as a reference; voice now lives in the Leptos app and the daemon. Both are gone, along with the macOS bundler script and the planning notes that were only about the GPUI app. The Surface lockfile drops from 972 to 335 packages; none was added and no remaining version moved. Comments that pointed into the deleted crate now state the rule themselves; no Rust code changed.
