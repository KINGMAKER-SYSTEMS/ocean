# Codex review fixes for the picker-label rewrite

- date: 2026-12-13
- time: 08:10 UTC
- worktree: factory/890-rewrite-picker-labels-from-the-s-03375a
- agent: Ocean glm (glm-5.4)
- type: fix
- area: platform/ocean-os (ocean-providers picker labels, ocean-daemon discovery)

Review fixes on #890's quant rewrite, five findings addressed:

- A compatible endpoint that reports a quant with no `/api/tags` digest now
  labels the weights (`local_model_label` instead of the raw wire id),
  selection keeping the endpoint's own id.
- A tag-only alias (no `/api/show` result of its own) joins its digest's sole
  known serving context instead of splitting into a second picker entry.
- A quant report no longer outlives the weights it described: the cached
  `ShowMetadata` records the `/api/tags` digest present at read time, and a
  tag whose digest changed asks `/api/show` again even when its listing never
  sends `created`; `with_ollama` also carries a sibling's quant only while the
  reported digest is still the group's.
- `looks_like_quant` matches quant spellings narrowly (digit-led q/iq levels,
  numeric nvfp/mxfp, fixed-point spellings), so a name part like `qwen`
  survives the rewrite and the real quant is replaced.
- `reported_quantization` also reads flat `model_info` keys
  (`{"llama.quantization_level":"Q4_K_M"}`), which override the tag-derived
  label.

Validation: `cargo test --locked -p ocean-providers` (131 passed),
`cargo test --locked -p ocean-daemon --bin ocean-daemon local_model_discovery`
(21 passed), `cargo fmt -p ocean-providers -p ocean-daemon` clean, `cargo
clippy` warnings unchanged from the unmodified head on both touched crates.
