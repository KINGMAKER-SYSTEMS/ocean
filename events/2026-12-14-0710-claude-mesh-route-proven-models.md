# A freshly started daemon routes the mesh models a peer proved

- date: 2026-12-14
- time: 07:10 UTC
- worktree: claude/mesh-route-proven-models
- agent: Claude (claude-opus-5-5)
- type: fix
- area: platform/ocean-os (ocean-daemon local model discovery, ocean-providers selection check)

A mesh peer's listing is served from its last verified listing, and a listing
is verified only once every model's capability lookup completes. When one
model's `/api/show` kept failing (the Studio's gateway answered 502 for both
`qwen4-uncensored` tags while their backend was down), every refresh stayed
unverified. Daemons running from before that kept serving their last good
listing, but any daemon that started afterwards had none, so `Entry::serving`
returned nothing and the peer contributed no routes at all: three of five fleet
daemons showed `ocean_mesh_peer_models{peer="studio"} 0` while the peer
answered and ten of its twelve models reported tool support.

Before any listing is verified, `serving` now builds one from the latest
unverified answer: each model whose own lookup shows it calls tools, with its
digest, quantization, context and size. A model known only through weights it
shares, and any model whose lookup did not complete, is not routed, since
discovery can veto, never invent, a route. Those listed-but-unrouted models
are carried as `DiscoveredLocalModels::unverified`, and `check_local_selection`
treats a selection of one as unverified rather than refusing it, so serving a
partial listing adds no veto. Once a verified listing lands, it is served as
before. `Served::tools` now holds the own-or-weights tool verdict that
`retain_served` already used.

## Validation

- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`: 32
  passed, including the new `a_fresh_daemon_routes_what_a_partial_answer_proved`
  (a peer with one model whose lookup never answers: the proven model routes,
  the silent one is unverified, the peer is reachable). On this host,
  `a_busy_mesh_peer_keeps_its_models_ready` and
  `a_model_on_new_weights_routes_once_its_own_lookup_shows_tools` fail on the
  first run after a rebuild and pass on reruns, as on `main`.
- `cargo test -p ocean-providers --lib`: passed, including the new
  `a_mesh_model_whose_lookup_has_not_completed_is_not_refused`;
  `native_cli::tests::a_probe_is_reused_while_fresh` failed once under parallel
  load and passes alone (unrelated).
- `cargo clippy -p ocean-daemon --all-targets`: no finding in changed lines.
