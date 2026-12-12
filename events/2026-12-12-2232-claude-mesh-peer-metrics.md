# Mesh peer standing on /metrics and in the log

- date: 2026-12-12
- time: 22:32 UTC
- worktree: claude/mesh-peer-metrics
- agent: Claude (claude-opus-5-5)
- type: feat
- area: platform/ocean-os (ocean-daemon mesh discovery, metrics)

A mesh peer that stopped answering showed only as `ready: false` on each
`/v1/models` route, a request that takes seconds, and was logged at debug, so
an afternoon-long loss of a peer on three daemons went unnoticed. `/metrics`
now carries per peer `ocean_mesh_peer_up`, `ocean_mesh_peer_models` and
`ocean_mesh_peer_last_answer_age_seconds`, read from the discovery cache
without asking the peer. The log warns once when a peer is silent past the
offline window, counted from its last answer or, for a peer that never
answered, from the first ask (so a peer slow to answer its first, inline ask
at startup is not reported), and says when it answers again.

Validation from `platform/ocean-os`:

- `cargo check -p ocean-daemon --tests` on this branch.
- New tests: `metrics::tests::mesh_peers_render_as_labelled_gauges`,
  `local_model_discovery::tests::each_configured_peer_reports_how_it_stands`,
  `local_model_discovery::tests::a_peer_is_reported_silent_only_past_the_offline_window`
  (run by CI's daemon test step).
