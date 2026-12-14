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
sharing a listed model's weights, with each one's digest, and whether
`/api/tags` answered. The discovery entry keeps that until the next verified
listing, and the last good listing is served (and counted on `/metrics`) only
for models still served on the weights they were checked on; while
`/api/tags` is unknown, the last known aliases of a listed model stay. Nothing
is deleted, so a model listed again routes again at once.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-daemon`, `cargo check -p ocean-daemon --tests`.
- New tests `local_model_discovery::tests::a_model_the_peer_stops_listing_stops_routing_while_another_is_unverified`
  and `an_alias_routes_while_unverified_only_on_the_weights_it_was_checked_on`
  (run by CI's daemon test step).
