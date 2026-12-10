# Prevent duplicate daemon recovery after slow TUI health probes

- date: 2026-12-10
- time: 13:23 UTC
- worktree: factory/296-tui-spawns-a-second-daemon-when-2cbc83
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: ocean-tui health/autostart; ocean-daemon startup

## Change

Preserve typed reqwest health errors and permit TUI autostart only for
non-timeout connection failures. Probe deadlines, request timeouts, HTTP
errors and decode failures still degrade health without starting a process.
Reserve and retain the daemon's primary HTTP listener before runtime/store
initialization and restart recovery, so an occupied address cannot cause a
second daemon to sweep shared stores. Update owning contracts and validation
index. No dependency, schema, workflow or deployment changes.

## Validation

Run from platform/ocean-os with the factory scratch Cargo/temp directories:

- `cargo test --locked -p ocean-tui --bin ocean-tui shell::daemon_boot::tests`: passed, 29 tests, including refused connection, HTTP/decode failures and outer/reqwest timeout regression cases.
- `cargo test --locked -p ocean-daemon --test startup_bind`: passed, 1 isolated real-process test; occupied ephemeral port fails before creating room or configuration stores. The child bounds Git discovery because factory TMPDIR is inside the checkout; the production cwd guard remains enabled.
- `cargo check --locked -p ocean-tui`: passed.
- `cargo build --locked -p ocean-daemon -p ocean-tui`: passed.
- `cargo build --locked -p ocean-tui --release`: passed.
- Changed-file `rustfmt --check --edition 2021 --config skip_children=true`: passed for app.rs, client.rs, daemon_boot.rs, daemon main.rs and startup_bind.rs.
- `git diff --check`: passed.
- `cargo fmt --all --check`: blocked by pre-existing formatting outside changed files, including ocean-hashline and ocean-oauth.
- `cargo clippy --locked -p ocean-tui -p ocean-daemon --bins -- -D warnings`: blocked by pre-existing ocean-hashline documentation lints.
- `cargo clippy --locked --no-deps -p ocean-tui -p ocean-daemon --bins -- -D warnings`: blocked by 12 pre-existing daemon warnings (dead code and unrelated module lints); no diagnostics in changed logic. Unrelated files left untouched.
