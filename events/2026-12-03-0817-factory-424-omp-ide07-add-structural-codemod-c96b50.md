time: [08:17 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-424-c96b50, attempt 3]
worktree: [factory/424-omp-ide07-add-structural-codemod-c96b50]
type: [implementation]
area: [ocean-os] [ocean-ast] [ocean-runtime] [ocean-daemon] [OMP IDE07]

Wired single-file Tree-sitter queries, bounded turn-local replacement previews,
one-use operator decisions and atomic file replacement through the Ocean OS
tool loop. Surface opts in to the full preview card. Recorded the grammar provenance in the Ocean OS notice.

Validation from `platform/ocean-os`:
- `cargo test --locked --offline -p ocean-runtime --lib --test agent_loop_e2e ast_edit` passed five tests.
- `cargo test --locked --offline -p ocean-daemon --bin ocean-daemon structural_edits_require_the_surface_permission_ui` passed.
- `cargo test --locked --offline -p ocean-agent-sdk --lib structural_edit_previews_require_explicit_client_opt_in` passed.
- `cargo build --locked --offline -p ocean-daemon` and `cargo run --locked --offline -p xtask -- docs-check` passed.

The Surface Cargo test `cargo +1.97.0 test --locked -p ocean-surface-ui --bin ocean-surface-ui permission_actions_require_focused_submitter_authority` was blocked by crates.io DNS while fetching `console_log`. The same fixture passed when compiled in isolation with the production Island predicate and permission type.

Independent source review confirmed the canonical target binding and verified that
only Surface's full preview card can approve structural edits in the first-party UI.
