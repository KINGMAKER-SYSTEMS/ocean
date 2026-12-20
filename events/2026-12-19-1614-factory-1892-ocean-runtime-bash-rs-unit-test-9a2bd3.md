# Unit-test BashTool argv_mode defaults (#1892)

worktree: factory/1892-ocean-runtime-bash-rs-unit-test-9a2bd3
date: 2026-12-19
time: 16:14 UTC
agent: glm-rt (claude sonnet)
type: test
area: platform/ocean-os/crates/ocean-runtime/src/tools/bash.rs

Added `argv_mode_off_by_default_and_on_after_with_argv_mode` to the existing `mod tests`: BashTool::new() and BashTool::for_cwd(tmp) report argv_mode() == false, and both constructors' with_argv_mode() result reports true. Test-only change.

Validation: `cargo test -p ocean-runtime bash` passed, including the new test; targeted rustfmt and Clippy checks on bash.rs passed.
