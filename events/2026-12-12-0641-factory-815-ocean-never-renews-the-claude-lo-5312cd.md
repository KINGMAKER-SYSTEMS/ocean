# Renew borrowed Claude CLI file logins before turn selection

- date: 2026-12-12
- time: 06:41 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/815-ocean-never-renews-the-claude-lo-5312cd
- type: fix
- area: Ocean OS provider credentials and turn-time OAuth renewal (#815)

Refresh expired/expiring native Claude file credentials before turn selection,
without importing them into Ocean's auth file. Preserve credential precedence,
CLI metadata and rotated refresh tokens; compare the original OAuth block under
shared custody before owner-only atomic publication. Concurrent turns wait for
renewal, failed exchanges cool down, and turn logs identify the selected login
source without credential bytes or paths. macOS keychain discovery is unchanged
and remains read-only.

Validation (from `platform/ocean-os`):
- `cargo test --locked -p ocean-providers native_claude`: 6 passed.
- `cargo test --locked -p ocean-agent --lib borrowed_claude_login_refresh`: 1 passed.
- `cargo test --locked -p ocean-agent --lib oauth_refresh -- --test-threads=1`: 12 passed.
- `cargo test --locked -p ocean-oauth store -- --test-threads=1`: 6 passed.
- `cargo fmt -p ocean-providers -p ocean-agent --check`: passed.
- `cargo clippy --locked -p ocean-providers -p ocean-agent --lib --tests --no-deps`: passed with existing unrelated warnings.

Acceptance fixture starts with only DeepSeek in Ocean auth.json and an expired
Claude CLI file access token with a valid synthetic refresh token. A loopback
issuer rotates it; concurrent renewal and a scripted Claude turn succeed without
rerouting to the ready Codex fallback. The inference fixture returns 401 unless
the renewed bearer is actually supplied. No live credentials or paid inference
were used; server deployment/live acceptance remains unverified.
