time: 2026-12-21 06:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: test
area: Ocean OS agent tests (Claude Code route pin)

Two ocean-agent tests failed on main because they predate commit 967c75d0
(Claude Code routes are re-read from the turn's env on every turn):
- `claude_code_pre_stream_failover_creates_session_with_route_pin` built a
  credentialed Claude Code primary but gave turn 1 no token in its env, so the
  route looked not ready and was rerouted at selection ("provider degraded at
  selection") before the scripted 429 ("rate limited") could happen.
- `ordinary_claude_code_real_turn_keeps_oauth_provider_pin` had no test env at
  all, so it read the real process env. It now gets its own env with a fake
  token, which also makes it hermetic.
Test-only change; runtime code untouched.

Validation: both fail on main 0a179b62 and pass 2/2 after. `cargo test -p
ocean-agent --lib` (skipping one test that reads the process env): 520 pass,
2 fail — `every_auth_route_*` / `every_catalog_model_*` ("k3" vs "k3.1-pro"),
which fail identically on main and are not touched here. `ocean-agent` clippy
--tests has 6 pre-existing errors on lines this change does not touch.
