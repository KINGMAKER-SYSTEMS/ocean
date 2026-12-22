# Kimi Coding refusal lookup matches the selected model verbatim

- worktree: factory/2375-follow-up-for-pr-2222-crates-oce-d29ff5
- date: 2026-12-22
- time: 03:30 UTC-5 (local EST)
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: fix
- area: ocean-os crates/ocean-providers/src/refusals.rs (#2375)
- validation: `cargo test --locked -p ocean-providers refusals` (21 passed, including new `a_kimi_coding_refusal_matches_the_selected_model_verbatim`)

`lookup_selection` mapped `ProviderId::KimiCoding` to the retired wire id
`"k3"`, so refusals the observer records under the selected id (for example
`k3.1-pro-highspeed`, which `Model::kimi_coding_k3` sends verbatim after PR
#2222 / #2210) never matched and Kimi Coding rows stayed marked ready during
an outage. Removed the special case so the projection uses the selected id
directly, matching the ocean-agent turn path. Added a unit test covering a
recorded refusal on `k3.1-pro-highspeed` surfacing through `for_config`.
