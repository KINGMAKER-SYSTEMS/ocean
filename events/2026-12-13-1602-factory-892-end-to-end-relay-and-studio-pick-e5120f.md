# End-to-end relay and studio picker fixtures proving real quant and context

- date: 2026-12-13
- time: 16:02 UTC
- worktree: factory/892-end-to-end-relay-and-studio-pick-e5120f
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: platform/ocean-os/crates/ocean-daemon

Fixture work for #892 on top of the landed tasks 1-4 (#888 #890 #889 #920
#919 #891): `stub_endpoint_with_details_on` adds the optional per-model
extra-details slot to the stub capability table (same signature family as
`stub_endpoint_on`, old call sites unchanged) and `relay_endpoint_on` is its
OpenAI-only relay shape: `/v1/models` entries carry `max_model_len` and no
`created` stamp, and no `/api/tags` is served. `mlx_show_details` now pins the
Qwen4 tags to `general.quantization_level: oQ4e-MTP`,
`qwen4moe.context_length: 1048576` and `num_ctx 1048576`, and the studio oMLX
fixture merges those details into both Qwen4 Studio routes' `/api/show`
bodies.

One production line: when `/api/show` reports no context for a model, the
listing's own serving state (`max_model_len` / `num_ctx`) fills
`configured_contexts`, so a relay's digest-less aliases still carry their real
context through the digest-group label fallback.

New test `a_relay_without_ollama_endpoints_reports_serving_metadata` asserts
the relay aliases keep one canonical route per distinct model name with the
listing-fed `1M ctx` label — the review round dropped the `num_ctx` line from
the relay listing so the asserted window can only come from the `/v1/models`
fallback, and counts the unfiltered route list instead of a name-filtered
subset. The existing route/label assertions were updated (main.rs mesh
catalog fixture, discovery
`ollama_digests_group_picker_entries_and_preserve_selections`, and the num_ctx
fixture now expecting `oQ4e · Studio · 32K ctx` with a 1M ctx sibling).

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon
local_model_discovery::tests` (25 passed) and `cargo test --locked
-p ocean-providers` (142 passed); the daemon mesh catalog fixture
`model_catalog_lists_mesh_peer_models_and_selects_them_with_their_peer` passes
with its updated labels. `cargo fmt -p ocean-daemon -- --check` and
`cargo clippy -p ocean-daemon` are clean of new diagnostics.
