# Surface scripts

Run commands from `apps/ocean-surface/` in the monorepo unless noted otherwise.
These utilities support the shared Leptos bundle and its client shells; the
normal development entry points remain [`run-surface.sh`](../run-surface.sh)
and [`run-tauri.sh`](../run-tauri.sh).

## Build and maintenance

- [`build-extension.sh`](build-extension.sh) — run `bash scripts/build-extension.sh`
  to build the release WASM bundle with Trunk and assemble the Chrome extension
  under `extension/dist/`. Requires Trunk and the Rust/WASM toolchain; replaces
  the existing generated `extension/dist/` directory.
- [`rebuild-tauri-app.sh`](rebuild-tauri-app.sh) — macOS operator-invoked native
  rebuild and install: `bash scripts/rebuild-tauri-app.sh`. Requires an existing
  `dist/index.html` (`trunk build --release`), Cargo and the Tauri CLI. Quit Ocean
  first: the script refuses to replace a running shell. It verifies compiled
  security guards, replaces `/Applications/Ocean.app` by default, checks the
  microphone usage description and clears the rebuild marker on success.
  `OCEAN_SURFACE_REPO`, `OCEAN_SURFACE_STATE_DIR` and `OCEAN_TAURI_APP_DEST`
  override the component, state and install paths.
- [`build-brand-assets.mjs`](build-brand-assets.mjs) — run
  `node scripts/build-brand-assets.mjs` on macOS with Playwright, system Chrome,
  `sips` and the Tauri CLI available to regenerate brand PNG/SVG assets and native icons.
- [`capture-gauntlet-cli.sh`](capture-gauntlet-cli.sh) — manual live diagnostic:
  `bash scripts/capture-gauntlet-cli.sh [session_id]` submits the Leptos Gauntlet
  prompt and writes `docs/screenshots/gauntlet-cli-output.txt`. Requires a running
  daemon and curl; uses the Ocean CLI when available (`OCEAN_CLI_PATH`), otherwise
  falls back to HTTP. `OCEAN_DAEMON_URL` overrides the daemon URL. This starts a
  real agent turn, not an offline test.

## Verification

- [`test-tauri-rooms.sh`](test-tauri-rooms.sh) — isolated native Rooms acceptance.
  `bash scripts/test-tauri-rooms.sh --validate` checks configuration and sources
  without starting a daemon or GUI; it requires Python 3, jq, curl, Trunk, Cargo,
  Git, tar and cmp. The default Stage0 mode builds and launches an isolated macOS
  app with the fixture endpoint supplied at launch. It steals focus and requires
  a dedicated login or CI environment, the explicit opt-in, and the daemon fixture.
- [`native-events.test.mjs`](native-events.test.mjs) —
  `node --test scripts/native-events.test.mjs` tests native event registration,
  readiness and replay ordering, and cleanup using mocked Tauri APIs.
- [`observatory-connection.test.mjs`](observatory-connection.test.mjs) —
  `node --test scripts/observatory-connection.test.mjs` guards the Ocean Floor
  connection dot's reactive class binding.
- [`observatory-forced-colors.test.mjs`](observatory-forced-colors.test.mjs) —
  `node --test scripts/observatory-forced-colors.test.mjs` checks the Ocean Floor
  forced-colors block in `styles/observatory.css`: attention priorities as text,
  borders instead of color tints, and the Highlight/HighlightText selected row.
- [`social-cards.test.mjs`](social-cards.test.mjs) —
  `node scripts/social-cards.test.mjs` runs the page script from `index.html`
  against a small fake page and checks the elements of the agent's TikTok,
  Instagram and map cards.
- [`sw-alerts.test.mjs`](sw-alerts.test.mjs) —
  `node --test scripts/sw-alerts.test.mjs` runs `public/sw.js` with a fake network
  and checks what an alert on a connected device says and where a tap on it leads.
- [`sw-connect.test.mjs`](sw-connect.test.mjs) —
  `node --test scripts/sw-connect.test.mjs` runs `public/sw.js` with a fake network
  and cache, and checks that a visit to Ocean's Connect page stores nothing and that
  the look for a newer version is not answered from the store.
- [`sw-wasm-magic.test.mjs`](sw-wasm-magic.test.mjs) —
  `node scripts/sw-wasm-magic.test.mjs` tests service-worker WASM integrity checks.
- [`surface-scripts.test.mjs`](surface-scripts.test.mjs) —
  `node scripts/surface-scripts.test.mjs` checks smoke/gauntlet contracts and
  rustup-proxy PATH precedence in build/deploy scripts and the launchd template.
  It also executes `finish.sh` with isolated command/launcher shims to check
  credential preflight and loopback auth-off behavior without network or builds.
  `OCEAN_TEST_BASH=/absolute/path/to/bash` selects another installed Bash for
  those executable fixtures; the default is `/bin/bash`.
- [`surface-auto-deploy.test.mjs`](surface-auto-deploy.test.mjs) —
  `node scripts/surface-auto-deploy.test.mjs` tests deployment and installer
  contracts with temporary Git fixtures and fixture build tools.
- [`extension-inventory.test.mjs`](extension-inventory.test.mjs) —
  `node scripts/extension-inventory.test.mjs` checks stylesheet order and copied
  CSS inventory; requires the generated `extension/dist/` bundle.
