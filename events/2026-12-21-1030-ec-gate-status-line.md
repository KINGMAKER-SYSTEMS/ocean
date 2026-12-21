time: 2026-12-21 10:30 UTC
date: 2026-12-21
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: feature + test + docs
area: Ocean OS local model gate (ocean-protocol providers/openai.rs, ocean-daemon main.rs, docs/OPERATIONS.md)

The local model gate now says its own state, per the house queue rule:
`model-gate <key> live L/S, queued N, oldest pending <age>[, removed K dead tickets][, STUCK]`.
- On demand: `ocean-daemon --gate-status` (exits before any startup work,
  like `--version`); exit 1 when a line is STUCK.
- On every wait: a waiting turn logs the line when its wait starts and each
  minute after (warn level when STUCK).
- Self-heal: reading removes tickets whose owner exited (same repair a waiter
  makes). STUCK (a waiter 15+ min old while a slot is free) is what is left
  after that; it means a live process holds a ticket but is not polling, which
  is not safe to clear automatically, so it is reported and exits non-zero.
Also: an end-to-end test that a turn on a server's relay URL waits for the
holder on its direct URL once both are named in OCEAN_LOCAL_SERVER (and does
not wait when unnamed). Mutation check: with the name ignored, it fails.

Validation: `gate_status_reports_live_queued_and_heals_dead_tickets`,
`a_named_alias_waits_for_the_holder_on_the_other_url`,
daemon `gate_status_flag_is_only_the_first_argument`. Demo against a staged
directory: `live 0/1, queued 1, oldest pending 1200s, removed 1 dead tickets,
STUCK`, rc=1. `cargo test -p ocean-protocol` all pass (338 unit + all
integration); clippy clean on protocol (known prompt_capture_env.rs:51) and
daemon bins; docs-check PASS.
