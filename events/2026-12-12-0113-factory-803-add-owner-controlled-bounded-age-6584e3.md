# #803 review repairs, attempt 3
- worktree: `factory/803-add-owner-controlled-bounded-age-6584e3`
- date: 2026-12-12; time: 01:13 EST; agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix; area: ocean-store / federation
- change: Skip historical scans for existing guards, cap initial seeding, and atomically publish Local opt-in on first credential installation or redemption; retries do not duplicate publication.
- scope: Reconciled origin/main locally; trimmed redundant tests to retain the 600-line PR bound. No network providers or containers used.
- validation: Targeted store agent_mention, credential and promot tests; daemon agent_mention, room_profile::tests, p2c_invite_bootstrap and p2c_redeem tests; package rustfmt and Clippy (daemon has existing warnings).
