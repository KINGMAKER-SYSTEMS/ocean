# Reconcile terminal provider errors with main (#834)

- date: 2026-12-12
- time: 17:55 UTC
- worktree: factory/834-an-errored-turn-hides-its-provid-834f0b
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os

Resolved the five conflicts while preserving main's configured round ceiling,
byte-idle timeout, and single interruption replay. Ordinary transient retries
can proceed after whitespace-only deltas. The loopback fixture verifies that
GLM body-decode and missing-terminal failures replay the failed round with
the completed tool result and expose the terminal provider cause separately
from the tool transcript.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-runtime --test round_retry -p ocean-daemon --test terminal_provider_error` passed all 9 tests.
- Targeted Clippy for the same binaries passed with existing warnings.
- Both resolved Rust files passed rustfmt, and `git diff --check` passed.
