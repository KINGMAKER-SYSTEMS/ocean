# Picker labels read the served quant and carry it across digest groups

- date: 2026-12-13
- time: 03:52 UTC
- worktree: factory/890-rewrite-picker-labels-from-the-s-03375a
- agent: Ocean glm (glm-5.4)
- type: feature
- area: platform/ocean-os (ocean-providers picker labels, ocean-daemon discovery struct)

`DiscoveredLocalModels` gains `served_quants`: the quant a tag's serving backend
reported (task 2 fills it from `/api/show`). `discovered_names` now labels from
the served quant — the selected tag's own report, then any sibling's report in
its `ollama_tags` digest group — rewriting the tag's quant token through the new
`replace_tag_quant` helper with a `looks_like_quant` predicate (q*/iq*/nvfp*,
fp16/fp8/bf16/f16/f8/mxfp4 and oMLX `o`-prefix spellings). Size parts survive
(`35b-a3b`), a whole Hugging Face variant is replaced, a variant-less tag gains
one, and `oq4e`/`oq4e-mtp`/`oq4e_mtp` label as `oQ4e`. When the selected alias
has no local state, the context suffix now comes from any model in the same
digest group that has one. `picker_models` also groups aliases without
`/api/tags` digests by identical `served_quants` entries, so quant aliases count
once; when a group carries a served quant it labels from its native tag.

Validation: `cargo test --locked -p ocean-providers` (126 passed), daemon
`local_model_discovery` bin tests (19 passed), `cargo fmt -p ocean-providers`,
`cargo clippy` unchanged from the base revision on both touched crates.
