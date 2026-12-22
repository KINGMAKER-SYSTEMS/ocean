# OCEAN_LOCAL_SERVER aliases and OCEAN_LOCAL_SERVER_PARALLEL cap

- worktree: factory/2292-add-ocean-local-server-aliases-a-6ef45e
- date: 2026-12-21
- time: 17:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/crates/ocean-protocol providers/openai.rs, docs/OPERATIONS.md (#2292, part of #2263)
- validation: `cargo test -p ocean-protocol providers::openai`; `cargo fmt -p ocean-protocol --check`.

Opt-in `OCEAN_LOCAL_SERVER` (`url=name`) makes URLs given one name share one host-wide gate line per model; `OCEAN_LOCAL_SERVER_PARALLEL` (`name=n`) caps requests across all models of a named server, taken after the model slot so lock order is fixed. With neither set behaviour is unchanged.
