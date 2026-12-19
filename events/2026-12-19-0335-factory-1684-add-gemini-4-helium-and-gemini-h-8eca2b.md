# Add gemini-4-helium to the Google catalog and routing (#1684)

- worktree: factory/1684-add-gemini-4-helium-and-gemini-h-8eca2b
- date: 2026-12-19
- time: 03:35 UTC
- agent: ocean-glm (Ocean glm/glm-5.3-flash) on local (factory run ocean-1684-8eca2b, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-providers
- validation: `cargo test --locked -p ocean-providers --lib` (180 passed, 0 failed), `cargo fmt -p ocean-providers -- --check` clean, `cargo clippy --locked -p ocean-providers --tests` clean from `platform/ocean-os`.

`known_models()` lists `gemini-4-helium` ("Gemini 4 Helium") between `gemini-4-carbon` and `gemini-3.8-flash`. `resolve_model_selection()` accepts `gemini-4-helium` and canonicalizes `gemini-helium` to it with the shared Gemini window/output (1,000,000 / 8,192); provider-prefixed forms (`google/…`, `gemini/…`) resolve through the existing prefix stripping, and `OCEAN_PROVIDER=google|gemini` pins canonicalize the bare alias too via `model_for_explicit_provider`. `model_effort_levels()` returns `low|medium|high` for `gemini-helium`-prefixed ids before the generic `gemini-` arm. Catalog-order, routable-production-ids, id-equals-resolved, tier and route tests updated or covered; the new route falls in the default tier, not Featured.
