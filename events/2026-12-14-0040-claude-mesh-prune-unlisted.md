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
the ids the endpoint listed, and the last good listing keeps only those (plus
Ollama alias tags sharing a kept model's weights). Nothing new is admitted
without verification, as before.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-daemon`, `cargo check -p ocean-daemon --tests`.
- New test `local_model_discovery::tests::a_model_the_peer_stops_listing_leaves_even_while_another_is_unverified`
  (run by CI's daemon test step).
