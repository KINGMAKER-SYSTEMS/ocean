# Require model identity before grouping quant-only entries

- date: 2026-12-13
- time: 10:35 UTC
- worktree: factory/920-label-picker-entries-from-served-05efba
- agent: ocean-glm
- type: fix
- area: platform/ocean-os/crates/ocean-providers

Address the Codex review finding on #933: `picker_models` grouped every
alias without a `/api/tags` digest by its served quantization alone
(`quant:<quant>@<position>`), so unrelated models the backend reported at
the same quantization (`qwen:7b-q4km` and `llama:8b-q4km`) collapsed into
one picker entry and the others could not be selected.

`picker_models` now requires model identity before it merges quant-only
aliases: a tag without a digest joins the group of siblings that name the
same model (new `tag_name`: the tag without its quantization segment) and
report the same served quantization, taking that group's digest when a
sibling has one. Differently named models keep one entry each, as the
crate contract requires (digest and serving context grouping). The
`discovered_names` label changes from the earlier entry are unchanged.

Tests: `a_served_quant_alone_never_merges_different_models` (the finding's
scenario stays two entries, in listing order) and
`an_alias_without_a_digest_joins_its_same_named_digest_group` replace
`aliases_served_without_digests_group_by_their_served_quant`.

Validation: `cargo test --locked -p ocean-providers` (136 passed),
`cargo test --locked -p ocean-daemon local_model_discovery`,
`cargo clippy -p ocean-providers --lib -- -D warnings` (fails only on three
pre-existing `needless_borrows_for_generic_args` lints on `main`, none in
the changed lines), `cargo fmt -p ocean-providers -- --check`.
