# Test types::mutation_effect and forward_mutations

- worktree: factory/2077-ocean-runtime-unit-test-types-mu-85cea3
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-runtime (#2077)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-runtime --test mutation_effect` passed (4 tests).

New tests/mutation_effect.rs calls mutation_effect and forward_mutations directly: no sink, FileMutation with distinct ids, no-op forwarding without sink, and in-order forwarding that skips non-FileMutation effects.
