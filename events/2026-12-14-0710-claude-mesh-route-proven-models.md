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

For a mesh peer, `serving` now adds, to the last good listing or to an empty one, each model
the latest unverified answer proved calls tools by its own lookup, with its
digest, quantization, context and size. A daemon started since, and a running
daemon for a model added since, route the same proven models. A model known
only through weights it shares, and any model whose lookup did not complete, is
not routed, since discovery can veto, never invent, a route. Every listed model
neither routed nor found without tools is carried as
`DiscoveredLocalModels::unverified`; `check_local_selection` treats a selection
of one as unverified, `discovered_bare_model` finds it like a listed model, and
`local_route_listed` leaves its picker route alone, so serving a partial
listing adds no veto. `Served::tools` now holds the own-or-weights tool verdict
that `retain_served` already used. Local endpoints, which refresh inline and
expire their listing, keep serving nothing before a verified listing.

With nothing cached for an endpoint, the refresh used to probe only the first
listed model and give up when its lookup failed, so a peer whose first-listed
model was the failing one proved nothing; and it asked the rest in batches of
eight, each batch waiting on its slowest lookup. The lookups now run in one
sliding window. While none has answered, `FIRST_PROBES` (4) models are asked at
once, and each that fails lets one more be asked, up to `UNDECIDED_PROBES` (4)
more, so a gateway without `/api/show` listing hundreds of models is asked four
(it was asked one) and an endpoint whose lookups all fail eight, not swept on
every refresh. Once one answers, every model still unknown is
asked, `SHOW_CONCURRENCY` (8) at a time, a hung lookup holding only its own
slot, and each answer kept as it lands, so a refresh that runs out of time
keeps what was learned. A lookup that fails fast (a reset, a 5xx) is asked once
more after the rest, once anything has answered; one that timed out has spent
its time on a busy backend and is not. Only every asked model's latest lookup
saying there is no capability endpoint lists the endpoint unfiltered, so a
not-found answer beside a failure routes nothing unverified. That is a choice:
the unfiltered listing routes models whose tools are unknown, which discovery
must not invent, so on mixed evidence the refresh stays unverified and the
endpoint is asked again on the next one. A 429 or 408 from
`/api/show` is now a failed lookup, so probes hitting a rate limit no longer
read as a missing capability endpoint and route every model unfiltered. A
fresh peer whose answer proved nothing is served nothing, as before, so it
refuses no selection and is retried inline.

A verified listing now records the models its lookups found without tools
(`without_tools`), and a model it refused stays refused rather than becoming
unverified when a later partial answer cannot repeat its lookup, until its
weights digest changes.

## Validation

- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`: 39
  passed, including the new `a_fresh_daemon_routes_what_a_partial_answer_proved`
  (a peer whose four first-listed models' lookups never answer, with an alias
  known only by its weights: the proven model routes, the others are
  unverified, the peer is reachable; a local endpoint on the same stub serves
  nothing), `a_peer_whose_probes_prove_nothing_serves_nothing` (a hung lookup
  and a not-found model: neither unfiltered nor an empty listing),
  `a_first_probe_that_fails_fast_is_asked_again` (a 502 then an answer, with
  and without `/api/show`: the listing completes),
  `an_endpoint_whose_lookups_all_fail_is_not_swept` (40 models, every lookup
  502 or 429: 8 lookups, not 40, and not unfiltered; every lookup 404: 4
  lookups, listed unfiltered),
  `a_hung_lookup_holds_only_its_own_slot` (one hung lookup, one 502 once in the
  sweep: every other model answered, the 502 on its retry, before the refresh
  timed out),
  `one_answer_after_failed_probes_has_every_model_asked` (30 models, the first
  four fail once: all 30 listed in one refresh) and `a_hung_first_probe_loses_no_other_answer` (the
  refresh times out on one hung probe and keeps the other two answers) and `a_model_added_since_the_verified_listing_routes_once_proven`
  (a new proven model routes beside the verified listing; a model without
  tools, here or in the verified listing, is refused, until it moves to new
  weights). On this host,
  `a_busy_mesh_peer_keeps_its_models_ready` and
  `a_model_on_new_weights_routes_once_its_own_lookup_shows_tools` fail on the
  first run after a rebuild and pass on reruns, as on `main`.
- `cargo test -p ocean-daemon --bin ocean-daemon`: 1331 passed.
- `cargo test -p ocean-providers --lib`: 145 passed, including the new
  `a_mesh_model_whose_lookup_has_not_completed_is_not_refused` (selection,
  picker route and bare id);
  `native_cli::tests::a_probe_is_reused_while_fresh` failed once under parallel
  load and passes alone (unrelated).
- `cargo clippy -p ocean-daemon --all-targets`: no finding in changed lines.
