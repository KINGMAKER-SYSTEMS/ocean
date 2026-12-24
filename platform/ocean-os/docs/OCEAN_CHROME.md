# Ocean-Chrome

Ocean drives a dedicated Chrome over the DevTools Protocol and shows a chat
side panel inside it. One conversation, lived in the daemon; the side-panel
cockpit auto-follows while Ocean drives the browser, then releases back to
your origin surface (TUI / PWA).

## Build

1. Build the extension (in the `ocean-surface` repo):
   ```bash
   cd ../ocean-surface && ./scripts/build-extension.sh
   ```
2. Copy it where the daemon expects it (sits next to the daemon's config dir):
   ```bash
   cp -r ../ocean-surface/extension "${XDG_CONFIG_HOME:-$HOME/.config}/ocean/chrome-extension"
   ```
3. Build + run the daemon:
   ```bash
   cargo build --workspace --release && OCEAN_ALLOW_REPO_CWD=1 ./target/release/ocean-daemon
   # (OCEAN_ALLOW_REPO_CWD=1: the startup guard refuses a repo cwd; supervised
   #  launches run from $HOME instead — see deploy/ocean-daemon.sh.)
   ```

The extension is optional — without it, Ocean still fully drives Chrome; you
just won't get the in-browser side panel. The daemon preloads the extension
only if `<config>/chrome-extension` exists.

## Extension ID and the one-time reload

The public `key` in `manifest.json` gives every unpacked install the same ID,
`iceinejoihmodmloohgboeheflhcdgmg`. It is the only extension
the daemon trusts by default; list any other extension's full
`chrome-extension://<id>` origin in `OCEAN_ALLOWED_ORIGINS`.

A side panel installed before the `key` was added still has its old ID and is
refused. Once: copy the updated `manifest.json` over the installed one (step 2's
folder, `<config>/chrome-extension/`), then press reload for Ocean at
`chrome://extensions`. If its ID does not change, remove it and load that folder
unpacked again. The daemon logs one warning when it refuses an extension.

## Use

Ask Ocean to do anything web ("open X, click Y, read me the result"). On the
first browser tool call the daemon launches Chrome with the extension
preloaded; the side panel auto-focuses while it works and releases when done.

Chrome launches **lazily** — only the first turn that needs a browser pays the
launch cost; after that the same window is reused for the daemon's lifetime.

## Tools

All exposed to the agent, permission-gated except the read-only ones:

| Tool | Permission | What it does |
|---|---|---|
| `browser_navigate` | ✅ prompts | Go to a URL |
| `browser_read_page` | read-only | Structured read of the page and its frames: title, URL, interactive elements (each with a `ref`), text, `visual_hint`. In parts sized to the model: `truncated` says how much there is, `from` goes on, `find` searches |
| `browser_screenshot` | read-only | JPEG of the page (for visual pages / canvas / video), at most 1280 pixels wide, with the factor that turns image pixels into click coordinates |
| `browser_click` | ✅ prompts | Click by `ref` (from read_page, also in a frame) or `x`/`y` pixel. A `ref` that matches no element, or several, clicks nothing |
| `browser_type` | ✅ prompts | Type into the focused element |
| `browser_key` | ✅ prompts | Press a key or combo (Enter, Tab, Ctrl+A, …); an unknown name is an error |
| `browser_scroll` | read-only | Scroll by a pixel delta |
| `browser_eval_js` | ✅ prompts | Run JS in the page |
| `browser_console` | read-only | Recent console output |
| `browser_network` | read-only | Recent network requests (resource timings) |
| `browser_capture_network` | prompts in the shared browser | Keep the requests of every tab from now on, with their text and JSON |
| `browser_captured_requests`, `browser_response_body` | read-only | List those requests; read what one brought back |
| `browser_downloads` | prompts in the shared browser | The files the browser has downloaded, with their paths. Waits up to 30 seconds for those still running |
| `browser_enable_downloads` | ✅ prompts | Put files into another folder than the usual one |

Every tool that acts on a page takes an optional `tab`, an id from
`browser_list_tabs`. Without it the tool acts on the active tab.

The shared browser (the default) is also yours, so your own tabs stay behind a
prompt. A read-only tool only reaches a tab that Ocean opened, switched to, acted
on or had as its active one; for any other it answers that `browser_switch_tab`,
which prompts, goes there. Starting a network capture prompts, because it keeps
what every tab loads; it goes on until that Chrome or Ocean ends. Listing the
downloads prompts, because files that you downloaded yourself are in the list. An
"always allow" for a tool that acts on a page covers every tab, yours too, until the
run ends. In a private or a leased browser every tab is Ocean's, and none of this
applies.

Perception is **hybrid**: prefer `browser_read_page` (cheap, precise); when it
reports `visual_hint: true` (canvas/video) or isn't enough, use
`browser_screenshot` + `browser_click` x/y.

## Profile

Logins persist in `<config>/chrome-profile`. Log into your accounts once in
Ocean's Chrome; the profile remembers them across restarts.

## Handoff

When a browser tool fires, the daemon emits `browser_activity { active: true }`
on `/v1/agent/events`. The side panel takes focus; the TUI shows a passive
note. When browser work ends it emits `active: false` and focus releases.

## Known limits (v1)

- `browser_console` only sees logs emitted **after** its first call this
  session (it installs the capture hook on first use). A CDP
  `Runtime.consoleAPICalled` listener is the richer follow-up.
- `browser_read_page` is blind to canvas/video content — use
  `browser_screenshot` + x/y clicks there.

## Setup snags & gotchas (learned the hard way)

These bit us during first bring-up; documented so they don't again.

- **Config dir is `~/.config/ocean-rs`, not `ocean-rs`'s sibling.** `APP_NAME`
  is `ocean-rs`, so the extension stages to `~/.config/ocean-rs/chrome-extension`
  and the (own) profile would be `~/.config/ocean-rs/chrome-profile`.
- **The daemon is supervised by a launchd agent** (`dev.ocean.ocean-daemon`,
  submitted ad-hoc via `launchctl submit`, keepalive on, no plist file). It
  auto-respawns the binary at `target/debug/ocean-daemon`. To pick up a new
  build: build that debug binary, THEN
  `launchctl kill TERM gui/$(id -u)/dev.ocean.ocean-daemon`. Build FIRST — the
  respawn races a slow build and will relaunch the old binary.
- **Chrome 148 removed `--load-extension`.** Command-line auto-loading of
  unpacked extensions is gone in current stable Chrome, and the
  `DisableLoadExtensionCommandLineSwitch` feature flag no longer overrides it.
  CDP `Extensions.loadUnpacked` is also "Method not available." on 148.
  Options: (a) load unpacked once manually at `chrome://extensions` (persists in
  the profile), or (b) drive **Chrome for Testing**, which still honors
  `--load-extension`.
- **Extension CSP forbids inline `<script>` and `<style>`.** The side panel must
  load its wasm init from an external file (`sidepanel.js`), not an inline
  `<script type="module">`, or it silently never mounts (blank panel). Any CSS
  must live in a linked stylesheet, never inline.
- **Side panel needs a `height:100%` fallback chain.** `100dvh` collapses in the
  side-panel document; `html,body,.ocean-surface { height:100% }` (with the
  `dvh` rules after, for the PWA tab) makes it fill the panel.
- **The extension talks straight to the daemon.** In `chrome-extension://`
  context there's no same-origin proxy, so the surface skips `/api/config` and
  uses `http://127.0.0.1:4780` directly (detected via `location.protocol`).
- **Real-profile login conflict.** To inherit the user's logins, the daemon
  points Chrome at the real Chrome user-data dir + `Default`
  (`OCEAN_CHROME_USER_DATA_DIR` / `OCEAN_CHROME_PROFILE` override). Chrome will
  NOT open a profile that another Chrome instance already has open — the user's
  everyday Chrome must be quit while Ocean drives that profile. Launching with
  the automation default-args (`enable-automation`) also makes sites refuse
  sign-in, so we strip them via `disable_default_args()` and add
  `disable-blink-features=AutomationControlled`.
