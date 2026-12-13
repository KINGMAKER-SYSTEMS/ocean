# Longhouse ModelHandle unit tests for identity, grouping and credential

- date: 2026-12-13
- time: 05:30 UTC
- worktree: factory/910-ocean-longhouse-agent-rs-unit-te-d8eb0e
- agent: ocean-studio (ocean-studio/qwen4-uncensored:35b-a3b-q4km@studio-fast)
- type: test
- area: platform/ocean-os (ocean-longhouse agent.rs)

`ModelHandle::model_id`, `correlation_group`, `has_credential` and
`from_provider_config` had no test coverage. Added a `#[cfg(test)] mod tests`
that builds handles from hand-written `ProviderConfig` values (no network, no
real keys, no env reads) and asserts: `model_id` returns the underlying model
id, not the roster alias; two aliases of one provider share a correlation
group while the same model under a second provider gets its own; and
`has_credential` tracks the resolved key's presence. `ask`/`resolve` stay
untested against live providers.

Verified with `cargo test -p ocean-longhouse agent::` (4 new tests pass) and
`cargo fmt -p ocean-longhouse`. Closes issue #910.