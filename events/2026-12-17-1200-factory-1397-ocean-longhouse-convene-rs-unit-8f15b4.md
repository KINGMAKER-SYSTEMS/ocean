# Unit-test independence_first_order in ocean-longhouse convene.rs (#1397)

- worktree: factory/1397-ocean-longhouse-convene-rs-unit-8f15b4
- date: 2026-12-17
- time: 12:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse
- validation: `cargo test --locked -p ocean-longhouse convene::tests::independence_first_order`

Added four direct tests for `independence_first_order` using `ScriptedHandle`
workers: all-distinct groups `[a,b,c]` -> `[0,1,2]`; mixed replicas
`[a,a,b,a,c]` -> `[0,2,4,1,3]`; all-replica `[a,a,a]` -> `[0,1,2]`; empty -> `[]`.
No production lines changed.
