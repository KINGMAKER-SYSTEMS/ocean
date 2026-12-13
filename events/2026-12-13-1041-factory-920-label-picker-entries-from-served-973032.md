# Label picker entries from served quants and group quant-only aliases

- date: 2026-12-13
- time: 10:41 UTC
- worktree: factory/920-label-picker-entries-from-served-973032
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: feat
- area: platform/ocean-os/crates/ocean-providers

Wire the served quant from `DiscoveredLocalModels::served_quants` into
`discovered_names` picker labels: fall back to a sibling of the same
`ollama_tags` digest group when the selected alias did not report one, run the
label tag through `replace_tag_quant`, and take a missing serving context from
a sibling in the same digest group (preferring a loaded runner, then the
largest context). The context formatter is now a small `count` closure shared
by both suffix paths.

In `picker_models`, aliases without a `/api/tags` digest group by their
identical `served_quants` entries keyed `quant:<quant>@<position>`, so one
quant report at one listing position is one picker entry instead of duplicate
entries for the same weights. In the label-tag preference, a group carrying a
served quant prefers its native tag over the Hugging Face alias, the inverse
of the existing HF preference, because the quant rewrites onto a served id.

New tests `served_quant_is_carried_across_grouped_aliases` (the issue's
acceptance scenario: relay alias and HF tag share digest `sha256:abc`, only
the HF tag reports `oQ4e`, and the relay alias's label becomes
`Qwen4 Uncensored 35B A3B · oQ4e · Studio · 32K ctx`) and
`aliases_served_without_digests_group_by_their_served_quant`.

Validation: `cargo test -p ocean-providers` (140 passed, was 138), and the
daemon `local_model_discovery` tests (23 passed) still green.
`cargo fmt -p ocean-providers -- --check` passes; `cargo clippy
-p ocean-providers --all-targets` reports only the pre-existing
borrowed-expression warnings on the base branch.
