# Claude renewal review repairs (#815)

- date: 2026-12-12
- time: 07:08 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/815-ocean-never-renews-the-claude-lo-5312cd
- type: fix
- area: Ocean OS borrowed Claude login renewal

Fixed all five distinct findings: cancellation-safe per-file renewal, route gating, publication preflight, symlink-target preservation, and published-but-not-durable reporting. Consolidated synthetic fixtures to respect the PR size cap; no dependencies or live credentials changed.
Validation from platform/ocean-os: `cargo test --locked -p ocean-providers native_claude` (5 passed); `cargo test --locked -p ocean-providers auth_file -- --test-threads=1` (10); `cargo test --locked -p ocean-agent --lib oauth_refresh -- --test-threads=1` (12); `cargo test --locked -p ocean-agent --lib borrowed_claude_login_refresh` (1); `cargo test --locked -p ocean-agent --lib load_resumable` (9); `cargo test --locked -p ocean-oauth store -- --test-threads=1` (6); `cargo fmt -p ocean-providers -p ocean-agent --check` and `cargo clippy --locked -p ocean-providers -p ocean-agent --lib --tests --no-deps` passed (existing unrelated warnings).
Acceptance: loopback issuer receives the expired CLI login's valid refresh token, its waiter is cancelled, an unrelated Codex turn completes while the issuer stalls, then rotation persists and the scripted Claude turn receives the renewed bearer without rerouting. Live server/inference acceptance remains unverified. The malformed missing/storage-error item named no defect; its load_resumable checks passed unchanged.
