# Let Clippy's findings fail a pull request

- worktree: feat/test-every-package
- date: 2026-12-24
- time: 22:17 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: gh-actions
- area: .github, ocean-os (xtask, dependency policy, lint findings)
- validation: on Linux `cargo fmt --all --check`, `cargo xtask docs-check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo check --locked -p ocean-daemon --features legacy-chromium`, `cargo deny check`, `cargo test --locked --no-fail-fast --workspace` (8,069 passed) and `python3 .github/run-script-tests.py rules installers`; a planted finding turns Clippy red; on macOS Clippy for ocean-tui, ocean-daemon and ocean-agent; `actionlint .github/workflows/ci.yml`

- `Lint` runs Clippy with `-D warnings`. The findings are repaired: fifteen on Linux, one in code that only macOS compiles. Five of them stay behind an allow on the item, with the reason.
- `cargo deny check` is complete on main and in manual runs. A pull request checks licenses, bans and sources, because a new advisory appears without any commit and would stop every pull request at once.
- tokio, url, rustix, serde_json and pulldown-cmark move to releases without known defects. `deny.toml` lists the advisories that no usable version repairs yet, why Ocean is not exposed, and what removes each entry. The one to act on is SQLite: the fix needs rusqlite 0.41 and with it Rust 1.89.
- The workflow folders inside `platform/ocean-os` and `apps/ocean-surface` are gone; GitHub never read them. `cargo xtask ci` loses `--skip-deny`, which only they used, and a test now keeps its commands equal to those of the root workflow.
