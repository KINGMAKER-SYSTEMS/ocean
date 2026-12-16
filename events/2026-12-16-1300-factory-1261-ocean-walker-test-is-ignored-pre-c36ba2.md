# ocean-walker is_ignored precedence tests (#1261)

- worktree: factory/1261-ocean-walker-test-is-ignored-pre-c36ba2
- date: 2026-12-16
- time: 13:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: platform/ocean-os/crates/ocean-walker/src/lib.rs

Added tests for `.ignore` whitelist over `.gitignore`, a nested `.gitignore`
`!` re-include affecting only the named file, and `.git/info/exclude`
applying only inside a repo. No production change.

Validation: `cargo test -p ocean-walker` filtered to the new tests (see run
summary); rustfmt check on the file.
