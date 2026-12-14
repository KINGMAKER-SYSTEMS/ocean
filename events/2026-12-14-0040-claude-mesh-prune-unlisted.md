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
the ids the endpoint serves now (its `/v1/models` ids plus each `/api/tags`
alias sharing a listed model's weights); the discovery entry keeps them until the next
verified listing, and the last good listing is served (and counted on
`/metrics`) only for those ids. Nothing is deleted, so a model listed again
routes again at once; nothing new is admitted without verification.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-daemon`, `cargo check -p ocean-daemon --tests`.
- New tests `local_model_discovery::tests::a_model_the_peer_stops_listing_stops_routing_while_another_is_unverified`
  and `an_alias_the_peer_still_tags_keeps_routing_while_a_refresh_is_unverified`
  (run by CI's daemon test step).
