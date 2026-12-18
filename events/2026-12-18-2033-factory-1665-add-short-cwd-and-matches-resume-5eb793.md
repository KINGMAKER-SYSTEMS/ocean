# Add short_cwd and matches_resume_query helpers (#1665)

- worktree: factory/1665-add-short-cwd-and-matches-resume-5eb793
- date: 2026-12-18
- time: 20:33 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1665-5eb793, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui sessions::` (28 passed, 0 failed, 2 ignored) and
  `cargo fmt -p ocean-tui -- --check` clean from `platform/ocean-os`;
  `cargo clippy --locked -p ocean-tui --all-targets` reported 0 warnings/errors in changed files
  (failed only on pre-existing `clippy::unused_io_amount` in untouched `crates/ocean-tui/src/shell/daemon_boot.rs:486`).

Added `pub fn short_cwd(cwd: &Path, home: Option<&Path>) -> String` and
`pub fn matches_resume_query(session: &Session, query: &str) -> bool` (both `#[allow(dead_code)]`,
unwired from the picker) to `platform/ocean-os/crates/ocean-tui/src/shell/sessions.rs` along with
unit tests covering injected-home abbreviation edge cases and case-insensitive title/cwd/id-prefix
matching. Documented in `platform/ocean-os/crates/ocean-tui/AGENTS.md` that `short_cwd` takes an
injected `home` and never reads process `HOME`.
