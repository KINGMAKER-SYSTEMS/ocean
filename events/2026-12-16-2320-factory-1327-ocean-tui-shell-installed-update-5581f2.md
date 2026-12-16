# ocean-tui shell/installed_update.rs unit tests (#1327)

- worktree: factory/1327-ocean-tui-shell-installed-update-5581f2
- date: 2026-12-16
- time: 23:20 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1327-5581f2)
- type: tests
- area: platform/ocean-os/crates/ocean-tui/src/shell/installed_update.rs

Added direct unit tests for is_revision (true for 12, 40, 64 and mixed-case hex;
false for 11 chars, 65 chars, empty, and 40 chars with 'g' or a space) and
package_version (Ocean package with semver version yields the version; another
package name, non-semver version, invalid JSON and missing file yield None).
No production code changed.

Validation: `cd platform/ocean-os && cargo test -p ocean-tui installed_update::`.
