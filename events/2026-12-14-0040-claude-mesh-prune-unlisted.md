# A model a mesh peer stops listing stops routing

- date: 2026-12-14
- time: 00:40 UTC
- worktree: claude/mesh-prune-unlisted
- agent: Claude (claude-opus-5-5)
- type: fix
- area: platform/ocean-os (ocean-daemon local model discovery)

A refresh whose capability lookups did not all complete returned
`Refresh::Unverified` and left the last good listing untouched, and a mesh
peer's last good listing never expires. When a peer swapped its backend so
that it listed fewer models and one new model's `/api/show` failed, every
refresh stayed unverified and the daemon kept offering the dropped models as
ready indefinitely; picking one failed at the peer. `Unverified` now carries
what the endpoint serves now: its `/v1/models` ids and each `/api/tags` alias
sharing a listed model's weights, with each one's digest and, where its own
lookup completed, whether it calls tools; and whether `/api/tags` answered.
The discovery entry keeps that until a verified listing; any answer asked
before the newest listing that already landed is ignored and leaves the
refresh state alone. The last good listing is then served (and counted on
`/metrics`) only for what is still served: a model this refresh found without
tools (itself, or the weights it is tagged on) stops routing and leaves the
tag groups; a model whose lookup has not completed is unknown and routes on; a
model on new weights takes the quantization and context its own lookup just
reported in place of the old ones; while `/api/tags` is unknown, the last
known aliases of a kept model that calls tools stay. Nothing is deleted, so a
model listed again routes again at once.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-daemon`, `cargo check -p ocean-daemon --tests`.
- `cargo clippy -p ocean-daemon --tests`: no finding in changed lines.
- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`:
  29 passed, serially and three times in parallel.
- New tests in `local_model_discovery::tests`:
  `a_model_the_peer_stops_listing_stops_routing_while_another_is_unverified`,
  `an_alias_routes_while_unverified_while_its_weights_call_tools`,
  `a_model_on_new_weights_routes_once_its_own_lookup_shows_tools`,
  `an_unverified_answer_asked_before_a_verified_listing_is_ignored`.
