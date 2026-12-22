# Fixed Ocean extension ID, only extension the daemon trusts (#2499)

- time: 18:00
- date: 2026-12-22
- agent: claude (claude sonnet), factory run ocean-2499-dfb3dc
- type: fix
- area: platform/ocean-os daemon browser-origin policy, apps/ocean-surface extension
- worktree: factory/2499-give-the-ocean-chrome-extension-dfb3dc

The extension manifest carries a public `key`; the daemon trusts exactly that
`chrome-extension://` origin plus `OCEAN_ALLOWED_ORIGINS`. Installed side panels
need one reload. The stale stylesheet list in the extension inventory test now
includes `rooms-cards.css` and `rooms-attention.css`.

validation: `cargo test -p ocean-daemon` (1535 passed, 8 filesystem tests failed
only with TMPDIR under HOME; they pass with `TMPDIR=/tmp`), `cargo clippy -p
ocean-daemon`, `node scripts/extension-inventory.test.mjs`. Not tried in Chrome.
