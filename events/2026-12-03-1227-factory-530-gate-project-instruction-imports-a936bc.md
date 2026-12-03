time: [12:27 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-530-a936bc, attempt 1]
worktree: [factory/530-gate-project-instruction-imports-a936bc]
type: [feature]
area: [ocean-agent]

Issue #530. Gate Codex and Claude project instruction fallbacks on named
operator grants in `ocean.toml`, keyed by each canonical turn workspace root.
Native `AGENTS.md` takes precedence and `.ocean/AGENTS.md` applies within its
subtree. Scope discovery to the current Git checkout or standalone working
directory, confine regular-file reads, preserve prompt budgets, and re-read
the allowlist on each turn.

Validation from `platform/ocean-os` on macOS:

- `cargo test --locked -p ocean-agent --lib project_instruction` passed 8 tests.
- `cargo fmt -p ocean-agent -- --check` passed.
- `cargo clippy --locked -p ocean-agent --lib --tests --no-deps` passed with existing warnings in unchanged files.
- `cargo xtask docs-check` and `git diff --check` passed.
- Windows-specific file handling remains unverified on this host.
