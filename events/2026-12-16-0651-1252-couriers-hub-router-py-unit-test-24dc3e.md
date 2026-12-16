# couriers hub router.py helper unit tests (#1252)

- worktree: factory/1252-couriers-hub-router-py-unit-test-24dc3e
- date: 2026-12-16
- time: 06:51 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: packages/ocean-agents/couriers/tests/test_router.py

Added stdlib unittest coverage for `session_key`, `session_id_for`,
`extract_reply` and `_split_router_args` in `couriers/hub/router.py`: explicit
key precedence and `unknown`/`dm` fallbacks, deterministic UUIDv5 session ids,
stdout/stderr/placeholder reply extraction, and the router-flag vs courier-argv
split (post-slash flags verbatim, flag-only input, missing value exits via
`die`). No network or daemon; production code unchanged.

Validation: `python3 -m unittest discover -s packages/ocean-agents/couriers/tests -p 'test_router.py'`.
