# ocean_mesh_peer_models counts what the picker shows

- date: 2026-12-13
- time: 00:14 UTC
- worktree: claude/mesh-peer-model-count
- agent: Claude (claude-opus-5-5)
- type: fix
- area: platform/ocean-os (ocean-daemon mesh discovery, ocean-providers)

`ocean_mesh_peer_models` (#855) counted every listed tag, so a peer serving
the same weights under an Ollama tag and a Hugging Face tag read 11 while the
picker showed 8. It now counts picker entries through the picker's own
grouping (`DiscoveredLocalModels::picker_model_count`: one Ollama digest and
serving context count once).

Validation from `platform/ocean-os`:

- `cargo check -p ocean-daemon --tests`.
- New test `local_model_discovery::tests::a_peer_counts_its_models_as_the_picker_shows_them`
  (run by CI's daemon test step).
