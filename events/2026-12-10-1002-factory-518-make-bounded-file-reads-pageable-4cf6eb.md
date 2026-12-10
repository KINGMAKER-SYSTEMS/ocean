# Make bounded file reads pageable and exactly recoverable (#518)

- date: 2026-12-10
- time: 10:02 EST
- worktree: factory/518-make-bounded-file-reads-pageable-4cf6eb
- agent: codex (codex)
- type: fix
- area: ocean-runtime read tool

Replace prefix-only disk reads with an EOF streaming scanner whose line window,
aggregate preview, and optional exact capture remain bounded. Report actual
half-open line and clipped-line ranges, retain exact binary and newline recovery
through verified registry artifacts, and refuse recovery publication after
quota exhaustion or source-version change. Keep hashline snapshots tied to the
complete exact UTF-8 source and the lines actually displayed.

Validation:
- `cargo test --locked --manifest-path platform/ocean-os/Cargo.toml -p ocean-runtime --lib tools::read::tests`: 11 passed.
- `cargo test --locked --manifest-path platform/ocean-os/Cargo.toml -p ocean-runtime --test hashline_wiring`: 11 passed.
