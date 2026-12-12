# Antigravity model list: split `agy models` rows on a tab

- date: 2026-12-12
- time: 05:54 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- worktree: factory/810-antigravity-model-list-split-agy-8293db
- type: fix
- area: Ocean OS native CLI discovery (`ocean-providers/src/native_cli.rs`) and daemon model catalog (#810)

`agy models` (agy 1.5.29) separates each model id from its label with one
TAB, but `parse_antigravity_models` split rows on two spaces, so every real
row failed the id check and the menu showed only `antigravity/auto`. Rows now
split on the first tab and fall back to the first run of two or more spaces
only when a row has no tab; both parts are trimmed. The id check, the
`gpt-oss-` skip, the cap and the cache are unchanged.

Validation: `cargo test -p ocean-providers --locked native_cli` (11 passed,
including the new `antigravity_model_rows_split_on_a_tab` over the exact
20-row tab-separated listing) and `cargo test -p ocean-daemon --locked
model_catalog_discovers_antigravity` (1 passed, fixture now tab-separated)
from `platform/ocean-os`. `cargo clippy -p ocean-providers --all-targets
--locked -- -D warnings` fails on three existing `needless_borrow` lints in
`ocean-providers/src/lib.rs` (2197, 2489, 2547); the same three fail on the
unchanged base head fff3c841 and none are in the changed code. Formatting of
both changed Rust files passes.
