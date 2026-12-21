# Unit-test StdioTransport take_child

- worktree: factory/2136-ocean-plugin-transport-rs-unit-t-450b06
- date: 2026-12-20
- time: 16:00 EST
- agent: ocean-claude
- type: test
- area: ocean-plugin (#2136)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-plugin take_child` (see summary).

Two unix tests in transport.rs: `take_child` returns a live child with a pid once spawned (killed and awaited), and a second `take_child` panics with "newly spawned transport owns child".
