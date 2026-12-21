# Test Invocation::minimize against the free minimize()

- worktree: factory/2080-ocean-minimizer-unit-test-invoca-2d516a
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-minimizer (#2080)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-minimizer --test invocation_minimize` passed (4 tests).

New tests/invocation_minimize.rs calls Invocation::minimize directly and compares it with minimize() for a supported git status, an unsupported cargo shape, an oversized capture, and several exit codes.
