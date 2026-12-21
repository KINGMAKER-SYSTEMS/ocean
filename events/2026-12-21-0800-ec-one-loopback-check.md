time: 2026-12-21 08:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider fallback (ocean-providers)

The fallback's "is this URL on this machine" check now parses URLs the same way
the local model gate does (`reqwest::Url`, already a dependency), so the two
agree on spellings the URL standard normalises. Before, `http://127.1/v1` (and
`2130706433`, `0x7f.0.0.1`) was gated as a local model but failed over as
hosted, so its history could go to a hosted model.

Validation: the same eight-row table runs in both crates
(`loopback_check_matches_the_gate_on_normalised_spellings`,
`loopback_check_matches_the_fallback_on_normalised_spellings`). Red in
ocean-providers on `http://127.1/v1`; green after; the gate's copy was already
green. `cargo test -p ocean-providers` all pass (191 unit + integration);
`ocean-protocol` lib 333 pass; clippy clean; ocean-agent and daemon compile;
docs-check PASS.
