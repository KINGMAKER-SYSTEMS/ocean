time: [09:51] [11-12-26] EST
agent: codex (codex), local factory run ocean-727-519d49, attempt 1
worktree: factory/727-invoke-trusted-project-commands-519d49
type: [feature-request] #727
area: [frontend] ocean-tui trusted project commands

Ported PR #651 head 7929b9f9's TUI consumer onto current mainline: fenced catalog refresh, native-first palette, explicit daemon intent, and tagged rejection recovery. Literal argument spacing survives submission; commands never enter the ordinary FIFO. Definite rejection clears obsolete stop pauses while preserving model saves; busy rejection keeps its barrier.
Validation: `cargo test --locked -p ocean-tui project_compat_command` (9 passed), `cargo test --locked -p ocean-tui definite_failure` (4 passed), `cargo check --locked -p ocean-tui`, `cargo build --locked -p ocean-tui --release`, scoped rustfmt checks, `cargo xtask docs-check`, and `git diff --check` passed. Cargo used `RUSTC_WRAPPER=` to bypass the inherited sccache socket-path limit.
Updated ocean-tui/AGENTS.md; parent contracts/indexes remain unchanged because ownership and structure are unchanged. Historical entries remain untouched. Issue #54's current-head maintainer approval gate remains; no installation, deployment, or live acceptance is claimed.
